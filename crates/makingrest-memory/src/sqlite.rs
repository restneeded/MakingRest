//! The default memory backend: one SQLite file on this machine. It is the source of truth
//! for records, confidence, status, links, evidence, and history.
//!
//! Records are never deleted. Every change appends a row to `history`. Search uses SQLite
//! full text search (FTS5) over the context, note, and error, plus exact fingerprint
//! lookup. Ranking is confidence times a recency factor with a half life per kind.

use crate::briefing::{estimate_tokens, render_record_line};
use crate::ckey::canonical_key;
use crate::clock::{Clock, SystemClock};
use crate::feedback::Feedback;
use crate::redact::redact;
use crate::tidy::{make_body_global, sanitize_attempts};
use crate::{
    ActionDescriptor, Briefing, ChangeKind, CheckResult, Confidence, ConsolidationReport,
    CrossCheck, Evidence, Fingerprint, FixOutcome, HistoryEntry, MemoryError, MemoryRecord,
    MemoryStore, ObservedOutcome, PlatformTag, PredictionOutcome, Query, RecordBody, RecordId,
    RecordKind, RecordStatus, RedactedText, Scope, Source, Stance, status_for,
};
use crate::{CheckKind, Origin, RecordMeta, Topic};
use crate::{Injection, InjectionPhase, StoreHealth};
use rusqlite::{Connection, OptionalExtension, Params, Row, TransactionBehavior, params};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS records (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL,
  source TEXT NOT NULL,
  scope TEXT NOT NULL,
  platforms TEXT NOT NULL,
  fingerprint TEXT,
  context TEXT NOT NULL,
  error TEXT,
  note TEXT NOT NULL,
  attempted_fix TEXT,
  outcome TEXT NOT NULL,
  confidence REAL NOT NULL,
  confirmations INTEGER NOT NULL DEFAULT 0,
  contradictions INTEGER NOT NULL DEFAULT 0,
  shown INTEGER NOT NULL DEFAULT 0,
  helped INTEGER NOT NULL DEFAULT 0,
  misled INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL,
  superseded_by INTEGER REFERENCES records(id),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  recency_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS records_fingerprint ON records(fingerprint);
CREATE TABLE IF NOT EXISTS evidence (
  record_id INTEGER NOT NULL REFERENCES records(id),
  kind TEXT NOT NULL,
  value TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS evidence_record ON evidence(record_id);
CREATE INDEX IF NOT EXISTS evidence_value ON evidence(kind, value);
CREATE TABLE IF NOT EXISTS links (record_id INTEGER NOT NULL, related_id INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS history (
  id INTEGER PRIMARY KEY,
  record_id INTEGER NOT NULL,
  at INTEGER NOT NULL,
  change TEXT NOT NULL,
  reason TEXT NOT NULL,
  evidence TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS history_record ON history(record_id);
CREATE VIRTUAL TABLE IF NOT EXISTS records_fts USING fts5(context, note, error);
/* What was shown to the model, one row per record. Added in memory v2 phase 0, ahead
   of the schema v3 migration, so it does not change user_version. */
CREATE TABLE IF NOT EXISTS injections (
  run_id TEXT NOT NULL,
  step INTEGER NOT NULL,
  phase TEXT NOT NULL,
  record_id INTEGER NOT NULL,
  tokens INTEGER NOT NULL,
  followed INTEGER,
  outcome TEXT
);
CREATE INDEX IF NOT EXISTS injections_run ON injections(run_id);
/* Notes a person deleted or purged, by canonical key, so they are not captured again.
   Added in memory v2 phase 6 with IF NOT EXISTS, so it does not change user_version. */
CREATE TABLE IF NOT EXISTS tombstones (
  project_id TEXT,
  ckey TEXT NOT NULL,
  reason TEXT NOT NULL,
  at INTEGER NOT NULL,
  record_id INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS tombstones_ckey ON tombstones(ckey);
";

/// The schema version this code writes. See docs/memory-v2.md, data model.
const SCHEMA_VERSION: i64 = 6;

/// Schema v3, from docs/memory-v2.md. Applied once, in one transaction, to a store at an
/// older version. Every new column is nullable or has a default, so old rows keep their
/// meaning. The full text index is rebuilt afterwards with the new columns.
const V3_STEPS: &[&str] = &[
    "ALTER TABLE records ADD COLUMN project_id TEXT",
    "ALTER TABLE records ADD COLUMN topic TEXT",
    "ALTER TABLE records ADD COLUMN slot TEXT",
    "ALTER TABLE records ADD COLUMN why TEXT",
    "ALTER TABLE records ADD COLUMN paths TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE records ADD COLUMN origin TEXT NOT NULL DEFAULT 'legacy'",
    "ALTER TABLE records ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE records ADD COLUMN ckey TEXT",
    "ALTER TABLE records ADD COLUMN distinct_runs INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE records ADD COLUMN last_used_at INTEGER",
    "ALTER TABLE records ADD COLUMN tokens INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE records ADD COLUMN check_kind TEXT",
    "ALTER TABLE records ADD COLUMN check_arg TEXT",
    "CREATE INDEX IF NOT EXISTS records_ckey ON records(project_id, ckey)",
    "CREATE INDEX IF NOT EXISTS records_slot ON records(project_id, slot)",
    "CREATE TABLE IF NOT EXISTS projects (
       id TEXT PRIMARY KEY, name TEXT NOT NULL, root_commit TEXT, remote TEXT,
       paths TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL,
       scanned_at INTEGER, manifest_hash TEXT
     )",
    "CREATE TABLE IF NOT EXISTS candidates (
       id INTEGER PRIMARY KEY, run_id TEXT NOT NULL, project_id TEXT, step INTEGER NOT NULL,
       origin TEXT NOT NULL, kind TEXT NOT NULL, topic TEXT, slot TEXT,
       trigger TEXT NOT NULL, action TEXT NOT NULL, why TEXT, paths TEXT NOT NULL DEFAULT '',
       ckey TEXT NOT NULL, weight REAL NOT NULL, evidence TEXT NOT NULL,
       state TEXT NOT NULL DEFAULT 'new',
       created_at INTEGER NOT NULL
     )",
    "CREATE INDEX IF NOT EXISTS candidates_run ON candidates(run_id, state)",
    "CREATE TABLE IF NOT EXISTS card_cache (project_id TEXT PRIMARY KEY, text TEXT NOT NULL, tokens INTEGER NOT NULL, input_hash TEXT NOT NULL, built_at INTEGER NOT NULL)",
    "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
    "DROP TABLE IF EXISTS records_fts",
    "CREATE VIRTUAL TABLE records_fts USING fts5(context, note, why, topic, error)",
    "INSERT INTO records_fts (rowid, context, note, why, topic, error)
       SELECT id, context, note, COALESCE(why, ''), COALESCE(topic, ''), COALESCE(error, '')
       FROM records",
];

/// Schema v4: game profiles, target versions, and game-scoped records. Applied once,
/// in one transaction, to a store at an older version.
const V4_STEPS: &[&str] = &[
    "ALTER TABLE records ADD COLUMN game_id TEXT",
    "ALTER TABLE records ADD COLUMN target_hash TEXT",
    "ALTER TABLE candidates ADD COLUMN game_id TEXT",
    "ALTER TABLE candidates ADD COLUMN target_hash TEXT",
    "ALTER TABLE re_facts ADD COLUMN stale INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE re_facts ADD COLUMN stale_reason TEXT",
    "CREATE INDEX IF NOT EXISTS records_game ON records(game_id)",
    "CREATE INDEX IF NOT EXISTS records_target ON records(target_hash)",
    "CREATE INDEX IF NOT EXISTS game_targets_hash ON game_targets(target_hash)",
];

/// The tables added in schema v4, created for every store before migrations run.
const GAME_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS games (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  exe_name TEXT NOT NULL DEFAULT '',
  engine TEXT,
  anti_cheat TEXT,
  preferred_mode TEXT,
  notes TEXT,
  install_root TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS game_targets (
  game_id TEXT NOT NULL,
  target_hash TEXT NOT NULL,
  exe_path TEXT NOT NULL DEFAULT '',
  arch TEXT,
  size INTEGER NOT NULL DEFAULT 0,
  version_label TEXT,
  role TEXT NOT NULL DEFAULT 'module',
  module TEXT NOT NULL DEFAULT '',
  is_current INTEGER NOT NULL DEFAULT 0,
  first_seen INTEGER NOT NULL,
  last_seen INTEGER NOT NULL,
  PRIMARY KEY (game_id, target_hash)
);
CREATE INDEX IF NOT EXISTS game_targets_hash ON game_targets(target_hash);
CREATE TABLE IF NOT EXISTS game_aliases (
  old_id TEXT PRIMARY KEY,
  old_name TEXT NOT NULL DEFAULT '',
  game_id TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS game_aliases_name ON game_aliases(old_name);
";

/// Columns the game tables gained in schema v5 and v6. A v6 store has one current version
/// per module and architecture; v5 had one per role, so sibling DLLs replaced each other.
const GAME_COLUMN_STEPS: &[&str] = &[
    "ALTER TABLE games ADD COLUMN install_root TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE game_targets ADD COLUMN role TEXT NOT NULL DEFAULT 'module'",
    "ALTER TABLE game_targets ADD COLUMN module TEXT NOT NULL DEFAULT ''",
];

/// Columns added after the first version, applied to a store that already exists.
const MIGRATIONS: &[&str] = &[
    "ALTER TABLE records ADD COLUMN shown INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE records ADD COLUMN helped INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE records ADD COLUMN misled INTEGER NOT NULL DEFAULT 0",
];

const COLUMNS: &str = "id, kind, source, scope, platforms, fingerprint, context, error, note, attempted_fix, outcome, confidence, confirmations, contradictions, shown, helped, misled, status, superseded_by, created_at, updated_at, recency_at, project_id, topic, slot, why, paths, origin, pinned, ckey, distinct_runs, last_used_at, tokens, check_kind, check_arg, game_id, target_hash";

/// A record is left out of ranked results (but still found by exact fingerprint) once
/// its recency factor drops below this, which is two half lives.
const DECAYED_BELOW: f64 = 0.25;
const DAY_MS: f64 = 86_400_000.0;
/// Most rows full text search hands to ranking.
const FTS_LIMIT: i64 = 200;
/// A conflicting lesson stays active only if it leads the next one by more than this.
const CONFLICT_MARGIN: f32 = 0.2;

pub(crate) fn backend(e: rusqlite::Error) -> MemoryError {
    MemoryError::Backend(e.to_string())
}

fn to_time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64)
}

/// Decay half lives by kind, from docs/memory-v2.md (tier 1 sweep). Facts, preferences,
/// and decisions never decay. Decay lowers rank, it never deletes.
pub(crate) fn half_life_days(kind: RecordKind) -> Option<f64> {
    match kind {
        RecordKind::Failure => Some(30.0),
        RecordKind::Mistake => Some(60.0),
        RecordKind::Lesson => Some(90.0),
        RecordKind::Win => Some(120.0),
        RecordKind::Fact | RecordKind::Preference | RecordKind::Decision => None,
    }
}

/// A record confirmed in this many distinct runs is core (docs/memory-v2.md, tier 1).
pub const CORE_RUNS: u32 = 3;
/// Days a core record is exempt from decay after its last confirmation or use.
pub const CORE_EXEMPT_DAYS: f64 = 180.0;

/// How much a record's rank is kept after `age_ms` since its last confirmation or use.
/// A core record does not decay for its first `CORE_EXEMPT_DAYS`.
pub(crate) fn recency_factor(kind: RecordKind, age_ms: i64, core: bool) -> f64 {
    let mut days = age_ms.max(0) as f64 / DAY_MS;
    if core {
        days = (days - CORE_EXEMPT_DAYS).max(0.0);
    }
    match half_life_days(kind) {
        Some(half) => 0.5f64.powf(days / half),
        None => 1.0,
    }
}

/// Words for a full text query: alphanumeric runs of three or more characters, at most
/// 16, each quoted so FTS5 treats them as plain terms.
fn fts_terms(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() >= 3)
        .filter(|w| seen.insert(w.clone()))
        .take(16)
        .collect()
}

fn encode_platforms(platforms: &[PlatformTag]) -> String {
    platforms
        .iter()
        .map(|p| p.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

pub(crate) fn encode_evidence_list(evidence: &[Evidence]) -> String {
    evidence
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn decode_evidence_list(text: &str) -> Vec<Evidence> {
    text.split_whitespace()
        .filter_map(|item| {
            let (kind, value) = item.split_once(':')?;
            Evidence::decode(kind, value)
        })
        .collect()
}

pub(crate) fn insert_evidence(
    conn: &Connection,
    id: i64,
    evidence: &[Evidence],
) -> Result<(), MemoryError> {
    for item in evidence {
        let (kind, value) = item.encode();
        conn.execute(
            "INSERT INTO evidence (record_id, kind, value) VALUES (?1, ?2, ?3)",
            params![id, kind, value],
        )
        .map_err(backend)?;
    }
    Ok(())
}

pub(crate) fn push_history(
    conn: &Connection,
    at: i64,
    id: i64,
    change: ChangeKind,
    reason: &str,
    evidence: &[Evidence],
) -> Result<(), MemoryError> {
    conn.execute(
        "INSERT INTO history (record_id, at, change, reason, evidence) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            id,
            at,
            change.as_str(),
            reason,
            encode_evidence_list(evidence)
        ],
    )
    .map_err(backend)?;
    Ok(())
}

/// A row of `records` before its text fields are checked.
struct RawRecord {
    id: i64,
    kind: String,
    source: String,
    scope: String,
    platforms: String,
    fingerprint: Option<String>,
    context: String,
    error: Option<String>,
    note: String,
    attempted_fix: Option<String>,
    outcome: String,
    confidence: f64,
    confirmations: i64,
    contradictions: i64,
    shown: i64,
    helped: i64,
    misled: i64,
    status: String,
    superseded_by: Option<i64>,
    created_at: i64,
    updated_at: i64,
    recency_at: i64,
    project_id: Option<String>,
    topic: Option<String>,
    slot: Option<String>,
    why: Option<String>,
    paths: String,
    origin: String,
    pinned: i64,
    ckey: Option<String>,
    distinct_runs: i64,
    last_used_at: Option<i64>,
    tokens: i64,
    check_kind: Option<String>,
    check_arg: Option<String>,
    game_id: Option<String>,
    target_hash: Option<String>,
}

impl RawRecord {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            kind: row.get(1)?,
            source: row.get(2)?,
            scope: row.get(3)?,
            platforms: row.get(4)?,
            fingerprint: row.get(5)?,
            context: row.get(6)?,
            error: row.get(7)?,
            note: row.get(8)?,
            attempted_fix: row.get(9)?,
            outcome: row.get(10)?,
            confidence: row.get(11)?,
            confirmations: row.get(12)?,
            contradictions: row.get(13)?,
            shown: row.get(14)?,
            helped: row.get(15)?,
            misled: row.get(16)?,
            status: row.get(17)?,
            superseded_by: row.get(18)?,
            created_at: row.get(19)?,
            updated_at: row.get(20)?,
            recency_at: row.get(21)?,
            project_id: row.get(22)?,
            topic: row.get(23)?,
            slot: row.get(24)?,
            why: row.get(25)?,
            paths: row.get(26)?,
            origin: row.get(27)?,
            pinned: row.get(28)?,
            ckey: row.get(29)?,
            distinct_runs: row.get(30)?,
            last_used_at: row.get(31)?,
            tokens: row.get(32)?,
            check_kind: row.get(33)?,
            check_arg: row.get(34)?,
            game_id: row.get(35)?,
            target_hash: row.get(36)?,
        })
    }
}

pub(crate) fn bad(what: &str, value: &str) -> MemoryError {
    MemoryError::Backend(format!("stored {what} `{value}` is not valid"))
}

/// The local SQLite memory store.
pub struct SqliteStore {
    path: Option<PathBuf>,
    pub(crate) conn: Connection,
    pub(crate) clock: Arc<dyn Clock>,
    /// Retrieval constants, the spec's starting values unless a tuning run changes them.
    pub(crate) tuning: crate::retrieve::RetrievalTuning,
    /// Off unless a host attaches one. See `retrieve::Embedder`.
    pub(crate) embedder: Option<Arc<dyn crate::retrieve::Embedder>>,
}

impl std::fmt::Debug for SqliteStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteStore")
            .field("path", &self.path)
            .finish()
    }
}

impl SqliteStore {
    /// Opens the store at `path`, creating the file, its folder, and the tables if needed.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, MemoryError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .map_err(|e| MemoryError::Backend(format!("{}: {e}", parent.display())))?;
        }
        let conn = Connection::open(path).map_err(backend)?;
        // Write-ahead logging lets executors in other processes write at the same time.
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(backend)?;
        Self::init(conn, Some(path.to_path_buf()))
    }

    /// A store that lives in memory only. Used in tests.
    pub fn in_memory() -> Result<Self, MemoryError> {
        Self::init(Connection::open_in_memory().map_err(backend)?, None)
    }

    fn init(mut conn: Connection, path: Option<PathBuf>) -> Result<Self, MemoryError> {
        conn.busy_timeout(Duration::from_secs(5)).map_err(backend)?;
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(backend)?;
        let has_records = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'records'",
                [],
                |_| Ok(()),
            )
            .optional()
            .map_err(backend)?
            .is_some();
        if version > SCHEMA_VERSION {
            return Err(MemoryError::Backend(format!(
                "the memory store is at schema version {version}, newer than this build reads ({SCHEMA_VERSION})"
            )));
        }
        // An existing store at an older version is copied once before it is changed,
        // because downgrade is not supported after the migration.
        if has_records
            && version < SCHEMA_VERSION
            && let Some(path) = &path
        {
            backup_once(&conn, path, version)?;
        }
        conn.execute_batch(SCHEMA).map_err(backend)?;
        conn.execute_batch(crate::re_evidence::RE_SCHEMA)
            .map_err(backend)?;
        conn.execute_batch(crate::re_case::CASE_SCHEMA)
            .map_err(backend)?;
        conn.execute_batch(crate::re_job::JOB_SCHEMA)
            .map_err(backend)?;
        conn.execute_batch(GAME_SCHEMA).map_err(backend)?;
        // A store written before the feedback columns existed still opens: each column
        // is added when it is missing and the migration is a no-op otherwise.
        for statement in MIGRATIONS {
            if let Err(e) = conn.execute_batch(statement)
                && !e.to_string().contains("duplicate column")
            {
                return Err(backend(e));
            }
        }
        if version < 3 {
            migrate_to_v3(&mut conn, has_records)?;
        }
        if version < SCHEMA_VERSION {
            migrate_games(&mut conn, version, has_records)?;
        }
        crate::re_evidence::migrate_re_knowledge(&mut conn)?;
        Ok(Self {
            path,
            conn,
            clock: Arc::new(SystemClock),
            tuning: crate::retrieve::RetrievalTuning::default(),
            embedder: None,
        })
    }

    /// Where the copy made before a migration of the store at `path` goes:
    /// `memory.db.bak-v<from version>` next to it.
    pub fn backup_path_for(path: &Path) -> PathBuf {
        backup_path(path)
    }

    /// The schema version of the open store.
    pub fn schema_version(&self) -> Result<i64, MemoryError> {
        self.conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(backend)
    }

    /// A value from the `meta` table.
    pub fn meta(&self, key: &str) -> Result<Option<String>, MemoryError> {
        self.conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)
    }

    /// Uses `clock` for every timestamp the store writes and for ages it computes.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Writes one row per record shown to the model, so the cost of memory and what was
    /// shown before an outcome can be read back later. The text around the records, such
    /// as a heading, is counted in the run's `Memory` event, not here.
    pub fn log_injection(
        &mut self,
        run_id: &str,
        step: u32,
        phase: InjectionPhase,
        rows: &[(RecordId, usize)],
    ) -> Result<(), MemoryError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        for (record, tokens) in rows {
            tx.execute(
                "INSERT INTO injections (run_id, step, phase, record_id, tokens) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![run_id, step, phase.as_str(), record.0 as i64, *tokens as i64],
            )
            .map_err(backend)?;
        }
        tx.commit().map_err(backend)
    }

    /// The injection rows of a run, in the order they were written.
    pub fn injections_for_run(&self, run_id: &str) -> Result<Vec<Injection>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT step, phase, record_id, tokens, followed, outcome FROM injections WHERE run_id = ?1 ORDER BY rowid",
            )
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![run_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })
            .map_err(backend)?;
        let mut out = Vec::new();
        for row in rows {
            let (step, phase, record, tokens, followed, outcome) = row.map_err(backend)?;
            out.push(Injection {
                run_id: run_id.to_string(),
                step: step.max(0) as u32,
                phase: InjectionPhase::parse(&phase).ok_or_else(|| bad("phase", &phase))?,
                record: RecordId(record.max(0) as u64),
                tokens: tokens.max(0) as usize,
                followed: followed.map(|f| f != 0),
                outcome,
            });
        }
        Ok(out)
    }

    /// Records in `scope` with this fingerprint that were written before `before_ms`.
    /// Used to tell a failure that memory already knew about from a new one.
    pub fn known_before(
        &self,
        scope: &Scope,
        fingerprint: &Fingerprint,
        before_ms: i64,
    ) -> Result<Vec<RecordId>, MemoryError> {
        let ids = self.ids(
            "SELECT id FROM records WHERE fingerprint = ?1 AND scope = ?2 AND created_at < ?3 ORDER BY id",
            params![fingerprint.as_str(), scope.to_db(), before_ms],
        )?;
        Ok(ids.into_iter().map(|id| RecordId(id as u64)).collect())
    }

    /// Counts that say whether the store is healthy, for one scope or for all of them.
    pub fn health(&self, scope: Option<&Scope>) -> Result<StoreHealth, MemoryError> {
        let wanted = scope.map(Scope::to_db);
        let mut stmt = self
            .conn
            .prepare("SELECT scope, status, confirmations FROM records")
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(backend)?;
        let mut health = StoreHealth::default();
        for row in rows {
            let (record_scope, status, confirmations) = row.map_err(backend)?;
            if wanted.as_ref().is_some_and(|w| *w != record_scope) {
                continue;
            }
            health.total += 1;
            match status.as_str() {
                "active" => health.active += 1,
                "flagged" => health.flagged += 1,
                "retired" => health.retired += 1,
                "superseded" => health.superseded += 1,
                _ => {}
            }
            if confirmations >= 2 && matches!(status.as_str(), "active" | "flagged") {
                health.confirmed_twice += 1;
            }
            *health.by_scope.entry(record_scope).or_default() += 1;
        }
        Ok(health)
    }

    /// The file behind the store, or None for an in memory store.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub(crate) fn ids<P: Params>(&self, sql: &str, params: P) -> Result<Vec<i64>, MemoryError> {
        let mut stmt = self.conn.prepare(sql).map_err(backend)?;
        let rows = stmt
            .query_map(params, |row| row.get::<_, i64>(0))
            .map_err(backend)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(backend)
    }

    fn raw(&self, id: RecordId) -> Result<RawRecord, MemoryError> {
        self.conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM records WHERE id = ?1"),
                params![id.0 as i64],
                RawRecord::from_row,
            )
            .optional()
            .map_err(backend)?
            .ok_or(MemoryError::NotFound(id))
    }

    fn evidence_of(&self, id: i64) -> Result<Vec<Evidence>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare("SELECT kind, value FROM evidence WHERE record_id = ?1 ORDER BY rowid")
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(backend)?;
        let mut out = Vec::new();
        for row in rows {
            let (kind, value) = row.map_err(backend)?;
            if let Some(evidence) = Evidence::decode(&kind, &value) {
                out.push(evidence);
            }
        }
        Ok(out)
    }

    fn hydrate(&self, raw: RawRecord) -> Result<MemoryRecord, MemoryError> {
        let evidence = self.evidence_of(raw.id)?;
        let linked = self
            .ids(
                "SELECT related_id FROM links WHERE record_id = ?1 ORDER BY rowid",
                params![raw.id],
            )?
            .into_iter()
            .map(|id| RecordId(id as u64))
            .collect();
        let platforms = raw
            .platforms
            .split(',')
            .filter(|p| !p.is_empty())
            .map(|p| PlatformTag::parse(p).ok_or_else(|| bad("platform", p)))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(MemoryRecord {
            id: RecordId(raw.id as u64),
            body: RecordBody {
                kind: RecordKind::parse(&raw.kind).ok_or_else(|| bad("kind", &raw.kind))?,
                source: Source::parse(&raw.source).ok_or_else(|| bad("source", &raw.source))?,
                scope: Scope::from_db(&raw.scope).ok_or_else(|| bad("scope", &raw.scope))?,
                platforms,
                fingerprint: raw.fingerprint.map(Fingerprint::from_normalized),
                context: raw.context,
                error: raw.error.map(RedactedText::from_redacted),
                note: raw.note,
                attempted_fix: raw.attempted_fix,
                outcome: FixOutcome::parse(&raw.outcome)
                    .ok_or_else(|| bad("outcome", &raw.outcome))?,
                evidence,
                linked,
                meta: RecordMeta {
                    origin: Origin::parse(&raw.origin).ok_or_else(|| bad("origin", &raw.origin))?,
                    topic: match raw.topic.as_deref().filter(|t| !t.is_empty()) {
                        Some(t) => Some(Topic::parse(t).ok_or_else(|| bad("topic", t))?),
                        None => None,
                    },
                    slot: raw.slot,
                    why: raw.why,
                    paths: raw
                        .paths
                        .split(',')
                        .filter(|p| !p.is_empty())
                        .map(str::to_string)
                        .collect(),
                    check: match (raw.check_kind.as_deref(), raw.check_arg) {
                        (Some(kind), Some(arg)) => Some((
                            CheckKind::parse(kind).ok_or_else(|| bad("check kind", kind))?,
                            arg,
                        )),
                        _ => None,
                    },
                    game_id: raw.game_id.clone(),
                    target_hash: raw.target_hash.clone(),
                },
            },
            confidence: Confidence::new(raw.confidence as f32),
            confirmations: raw.confirmations.max(0) as u32,
            contradictions: raw.contradictions.max(0) as u32,
            feedback: Feedback {
                shown: raw.shown.max(0) as u32,
                helped: raw.helped.max(0) as u32,
                misled: raw.misled.max(0) as u32,
            },
            status: RecordStatus::parse(&raw.status).ok_or_else(|| bad("status", &raw.status))?,
            superseded_by: raw.superseded_by.map(|id| RecordId(id as u64)),
            created_at: to_time(raw.created_at),
            updated_at: to_time(raw.updated_at),
            project_id: raw.project_id,
            game_id: raw.game_id,
            target_hash: raw.target_hash,
            ckey: raw.ckey,
            pinned: raw.pinned != 0,
            distinct_runs: raw.distinct_runs.max(0) as u32,
            last_used_at: raw.last_used_at.map(to_time),
            tokens: raw.tokens.max(0) as u32,
        })
    }

    /// One record by id, whatever its status.
    pub fn get(&self, id: RecordId) -> Result<MemoryRecord, MemoryError> {
        let raw = self.raw(id)?;
        self.hydrate(raw)
    }

    pub(crate) fn get_all(&self, ids: Vec<i64>) -> Result<Vec<MemoryRecord>, MemoryError> {
        ids.into_iter()
            .map(|id| self.get(RecordId(id as u64)))
            .collect()
    }

    /// Every record, newest first. Retired and superseded records only when asked.
    pub fn all(&self, include_inactive: bool) -> Result<Vec<MemoryRecord>, MemoryError> {
        let sql = if include_inactive {
            "SELECT id FROM records ORDER BY id DESC"
        } else {
            "SELECT id FROM records WHERE status IN ('active', 'flagged') ORDER BY id DESC"
        };
        let ids = self.ids(sql, params![])?;
        self.get_all(ids)
    }

    /// How many active and flagged records each project has, by project id, counted in
    /// the store rather than by loading every record.
    pub fn live_counts_by_project(
        &self,
    ) -> Result<std::collections::HashMap<String, usize>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT project_id, count(*) FROM records WHERE status IN ('active', 'flagged') AND project_id IS NOT NULL GROUP BY project_id",
            )
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as usize))
            })
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    /// Records written or checked during a run, found through their `run` evidence.
    pub fn records_for_run(&self, run_id: &str) -> Result<Vec<MemoryRecord>, MemoryError> {
        let ids = self.ids(
            "SELECT DISTINCT record_id FROM evidence WHERE kind = 'run' AND value = ?1 ORDER BY record_id",
            params![run_id],
        )?;
        self.get_all(ids)
    }

    /// Records linked to this one, in either direction.
    pub fn links_of(&self, id: RecordId) -> Result<Vec<RecordId>, MemoryError> {
        let ids = self.ids(
            "SELECT related_id FROM links WHERE record_id = ?1 UNION SELECT record_id FROM links WHERE related_id = ?1 ORDER BY 1",
            params![id.0 as i64],
        )?;
        Ok(ids.into_iter().map(|id| RecordId(id as u64)).collect())
    }

    /// The newest active failure recorded for exactly this context in the given scope
    /// (or globally) on the given platform. The runtime uses it to predict what an action
    /// that failed before will do this time.
    pub fn latest_failure_for_context(
        &self,
        context: &str,
        scope: &Scope,
        platform: PlatformTag,
    ) -> Result<Option<MemoryRecord>, MemoryError> {
        let ids = self.ids(
            "SELECT id FROM records WHERE kind = 'failure' AND status = 'active' AND context = ?1 ORDER BY recency_at DESC, id DESC",
            params![context],
        )?;
        for id in ids {
            let record = self.get(RecordId(id as u64))?;
            if scope_matches(&record.body.scope, scope) && record.body.applies_on(platform) {
                return Ok(Some(record));
            }
        }
        Ok(None)
    }

    /// Active failure records whose linked attempts failed or had no effect, with enough
    /// confidence to forbid repeating those attempts. Flagged records never forbid
    /// anything, because the world may have changed.
    pub fn forbidding_records(
        &self,
        scope: &Scope,
        platform: PlatformTag,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        let ids = self.ids(
            "SELECT id FROM records WHERE kind = 'failure' AND status = 'active' AND outcome IN ('failed', 'no_effect') AND attempted_fix IS NOT NULL ORDER BY id",
            params![],
        )?;
        Ok(self
            .get_all(ids)?
            .into_iter()
            .filter(|r| scope_matches(&r.body.scope, scope) && r.body.applies_on(platform))
            .filter(|r| r.confidence.at_least(Confidence::FORBID_AT_LEAST))
            .collect())
    }

    /// Ranked search. Returns each record with whether it was an exact fingerprint match.
    pub fn search(&self, query: &Query) -> Result<Vec<(MemoryRecord, bool)>, MemoryError> {
        let mut exact_ids = Vec::new();
        let mut other_ids = Vec::new();
        if let Some(fp) = &query.fingerprint {
            exact_ids = self.ids(
                "SELECT id FROM records WHERE fingerprint = ?1 ORDER BY id DESC",
                params![fp.as_str()],
            )?;
        }
        let terms = fts_terms(&query.text);
        if !terms.is_empty() {
            let expr = terms
                .iter()
                .map(|t| format!("\"{t}\""))
                .collect::<Vec<_>>()
                .join(" OR ");
            other_ids = self.ids(
                "SELECT rowid FROM records_fts WHERE records_fts MATCH ?1 ORDER BY rank LIMIT ?2",
                params![expr, FTS_LIMIT],
            )?;
        }
        if query.fingerprint.is_none() && terms.is_empty() {
            other_ids = self.ids("SELECT id FROM records ORDER BY id DESC", params![])?;
        }

        let now = self.clock.now_ms();
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        let tagged = exact_ids
            .into_iter()
            .map(|id| (id, true))
            .chain(other_ids.into_iter().map(|id| (id, false)));
        for (id, exact) in tagged {
            if !seen.insert(id) {
                continue;
            }
            let raw = self.raw(RecordId(id as u64))?;
            // A use resets the decay clock as a confirmation does.
            let recency_at = raw.recency_at.max(raw.last_used_at.unwrap_or(0));
            let record = self.hydrate(raw)?;
            if !query.include_inactive
                && matches!(
                    record.status,
                    RecordStatus::Retired | RecordStatus::Superseded
                )
            {
                continue;
            }
            if !query.kinds.is_empty() && !query.kinds.contains(&record.body.kind) {
                continue;
            }
            if !query_scope_matches(&record.body.scope, query) {
                continue;
            }
            if let Some(platform) = query.platform
                && !record.body.applies_on(platform)
            {
                continue;
            }
            let recency = recency_factor(
                record.body.kind,
                now - recency_at,
                record.distinct_runs >= CORE_RUNS,
            );
            if !exact && recency < DECAYED_BELOW {
                continue;
            }
            // Confidence says how true a note is; the feedback weight says whether
            // showing it has helped. A note that has misled twice ranks below one nobody
            // has tried, which is what stops the same bad advice coming back.
            let score = f64::from(record.confidence.value()) * recency * record.feedback.weight();
            found.push((record, exact, score));
        }
        found.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then(b.2.partial_cmp(&a.2).unwrap_or(Ordering::Equal))
        });

        let mut used = 0;
        let mut out = Vec::new();
        for (record, exact, _) in found {
            if out.len() >= query.max_records {
                break;
            }
            let cost = estimate_tokens(&render_record_line(&record, stance_for(&record)));
            if used + cost > query.max_tokens {
                continue;
            }
            used += cost;
            out.push((record, exact));
        }
        Ok(out)
    }

    pub(crate) fn set_status(
        &mut self,
        id: RecordId,
        status: RecordStatus,
        change: ChangeKind,
        reason: &str,
    ) -> Result<(), MemoryError> {
        let reason = &self.reason_for(id, reason)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "UPDATE records SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![status.as_str(), self.clock.now_ms(), id.0 as i64],
        )
        .map_err(backend)?;
        push_history(&tx, self.clock.now_ms(), id.0 as i64, change, reason, &[])?;
        tx.commit().map_err(backend)
    }

    /// The most recent confirmation or contradiction of a record, if any.
    fn last_judgement(&self, id: i64) -> Result<Option<ChangeKind>, MemoryError> {
        let change: Option<String> = self
            .conn
            .query_row(
                "SELECT change FROM history WHERE record_id = ?1 AND change IN ('confirmed', 'contradicted') ORDER BY id DESC LIMIT 1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)?;
        Ok(change.and_then(|c| ChangeKind::parse(&c)))
    }

    /// Records what showing a record did for an action: whether the advice was followed
    /// and whether the action then worked. This is the closed loop that lets a run prefer
    /// advice with a track record.
    pub fn note_feedback(
        &mut self,
        id: RecordId,
        followed: bool,
        succeeded: bool,
    ) -> Result<Feedback, MemoryError> {
        let (shown, helped, misled) = match (followed, succeeded) {
            (true, true) => (1, 1, 0),
            (true, false) => (1, 0, 1),
            _ => (1, 0, 0),
        };
        self.conn
            .execute(
                "UPDATE records SET shown = shown + ?1, helped = helped + ?2, misled = misled + ?3 WHERE id = ?4",
                params![shown, helped, misled, id.0 as i64],
            )
            .map_err(backend)?;
        self.feedback(id)
    }

    /// What showing a record has done so far.
    pub fn feedback(&self, id: RecordId) -> Result<Feedback, MemoryError> {
        self.conn
            .query_row(
                "SELECT shown, helped, misled FROM records WHERE id = ?1",
                params![id.0 as i64],
                |row| {
                    Ok(Feedback {
                        shown: row.get::<_, i64>(0)?.max(0) as u32,
                        helped: row.get::<_, i64>(1)?.max(0) as u32,
                        misled: row.get::<_, i64>(2)?.max(0) as u32,
                    })
                },
            )
            .optional()
            .map_err(backend)?
            .ok_or(MemoryError::NotFound(id))
    }
}

/// The `project_id` column for a scope: the project key, or None otherwise.
pub(crate) fn project_id_of(scope: &Scope) -> Option<&str> {
    match scope {
        Scope::Project(id) => Some(id.as_str()),
        Scope::Game(_) | Scope::Global => None,
    }
}

/// The `game_id` column for a scope: the game key, or None otherwise.
pub(crate) fn game_id_of(scope: &Scope) -> Option<&str> {
    match scope {
        Scope::Game(id) => Some(id.as_str()),
        Scope::Project(_) | Scope::Global => None,
    }
}

/// The id behind a project or game scope, used for tombstones and dropped-candidate keys.
pub(crate) fn scope_id_of(scope: &Scope) -> Option<&str> {
    match scope {
        Scope::Project(id) | Scope::Game(id) => Some(id.as_str()),
        Scope::Global => None,
    }
}

/// Copies the store to `<file>.bak-v<from>` next to it, unless that copy already exists.
/// `VACUUM INTO` writes a consistent copy even if another connection is open.
fn backup_once(conn: &Connection, path: &Path, from_version: i64) -> Result<PathBuf, MemoryError> {
    let backup = backup_path_from(path, from_version);
    if !backup.exists() {
        conn.execute("VACUUM INTO ?1", params![backup.to_string_lossy()])
            .map_err(|e| MemoryError::Backend(format!("backup to {}: {e}", backup.display())))?;
    }
    Ok(backup)
}

/// Where the copy made before the v2 migration goes: `memory.db.bak-v2` next to the store.
fn backup_path(path: &Path) -> PathBuf {
    backup_path_from(path, 2)
}

fn backup_path_from(path: &Path, from_version: i64) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(".bak-v{}", from_version.max(2)));
    path.with_file_name(name)
}

/// Applies the v3 steps and rebuilds the full text index in one transaction, so a
/// failure leaves the store as it was.
fn migrate_to_v3(conn: &mut Connection, existed: bool) -> Result<(), MemoryError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(backend)?;
    for step in V3_STEPS {
        if let Err(e) = tx.execute_batch(step)
            && !e.to_string().contains("duplicate column")
        {
            return Err(backend(e));
        }
    }
    if existed {
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('migrated_from', '2')",
            [],
        )
        .map_err(backend)?;
    }
    tx.execute_batch("PRAGMA user_version = 3")
        .map_err(backend)?;
    tx.commit().map_err(backend)
}

/// Applies the game schema steps and settles game identity in one transaction, so a store
/// is either fully canonical or as it was. Later opens leave the rows alone.
fn migrate_games(
    conn: &mut Connection,
    from_version: i64,
    existed: bool,
) -> Result<(), MemoryError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(backend)?;
    // Another process may have migrated the store while this one waited for the lock.
    let version: i64 = tx
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(backend)?;
    if version >= SCHEMA_VERSION {
        return Ok(());
    }
    for step in V4_STEPS.iter().chain(GAME_COLUMN_STEPS) {
        if let Err(e) = tx.execute_batch(step)
            && !e.to_string().contains("duplicate column")
        {
            return Err(backend(e));
        }
    }
    tx.execute_batch("DROP INDEX IF EXISTS game_targets_one_current")
        .map_err(backend)?;
    crate::canonical::canonicalize_games(&tx, SystemClock.now_ms())?;
    tx.execute_batch(
        "CREATE UNIQUE INDEX game_targets_one_current
         ON game_targets(game_id, module, arch) WHERE is_current = 1",
    )
    .map_err(backend)?;
    if existed && from_version >= 3 {
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('migrated_from', ?1)",
            params![from_version.to_string()],
        )
        .map_err(backend)?;
    }
    tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))
        .map_err(backend)?;
    tx.commit().map_err(backend)
}

/// True when a record with `record_scope` should be visible to a request for `wanted`.
/// Global records are visible to every project.
pub(crate) fn scope_matches(record_scope: &Scope, wanted: &Scope) -> bool {
    record_scope == wanted || *record_scope == Scope::Global
}

/// Whether a record's scope belongs in a query. Global records always apply; a query
/// with a game also sees that game's records; a query with no scope sees everything.
pub(crate) fn query_scope_matches(record_scope: &Scope, query: &Query) -> bool {
    if *record_scope == Scope::Global {
        return true;
    }
    if let Some(game) = &query.game_id
        && *record_scope == Scope::Game(game.clone())
    {
        return true;
    }
    match &query.scope {
        Some(scope) => record_scope == scope,
        None => query.game_id.is_none(),
    }
}

/// What a record says about an action, judged from its kind and outcome.
pub fn stance_for(record: &MemoryRecord) -> Stance {
    match record.body.kind {
        RecordKind::Failure => {
            let failed = matches!(
                record.body.outcome,
                FixOutcome::Failed | FixOutcome::NoEffect
            );
            if failed
                && record.body.attempted_fix.is_some()
                && record.status == RecordStatus::Active
                && record.confidence.at_least(Confidence::FORBID_AT_LEAST)
            {
                Stance::ForbidsApproach
            } else {
                Stance::WarnsOfFailure
            }
        }
        RecordKind::Lesson | RecordKind::Mistake | RecordKind::Win => Stance::SuggestsFix,
        RecordKind::Fact | RecordKind::Preference | RecordKind::Decision => Stance::Informs,
    }
}

impl SqliteStore {
    /// Writes a record that starts at `confidence` instead of its source's default, such
    /// as a scan fact at 0.7. A global record is sanitized before anything is written, by
    /// the same rules as a move to global, and refused when nothing of its note is left.
    pub fn record_with_confidence(
        &mut self,
        mut body: RecordBody,
        confidence: Confidence,
    ) -> Result<RecordId, MemoryError> {
        if body.scope == Scope::Global {
            make_body_global(&mut body, &self.project_names()?)?;
        }
        let now = self.clock.now_ms();
        let status = status_for(confidence);
        let meta = &body.meta;
        // The reason is free text like the note, so it goes through redaction here.
        let why = meta.why.as_deref().map(|w| redact(w).as_str().to_string());
        let ckey = canonical_key(&body.context, &body.note);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "INSERT INTO records (kind, source, scope, platforms, fingerprint, context, error, note, attempted_fix, outcome, confidence, confirmations, contradictions, status, superseded_by, created_at, updated_at, recency_at, project_id, topic, slot, why, paths, origin, ckey, check_kind, check_arg, game_id, target_hash) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, 0, ?12, NULL, ?13, ?13, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24)",
            params![
                body.kind.as_str(),
                body.source.as_str(),
                body.scope.to_db(),
                encode_platforms(&body.platforms),
                body.fingerprint.as_ref().map(Fingerprint::as_str),
                body.context,
                body.error.as_ref().map(RedactedText::as_str),
                body.note,
                body.attempted_fix,
                body.outcome.as_str(),
                f64::from(confidence.value()),
                status.as_str(),
                now,
                project_id_of(&body.scope),
                meta.topic.map(Topic::as_str),
                meta.slot,
                why,
                meta.paths.join(","),
                meta.origin.as_str(),
                ckey,
                meta.check.as_ref().map(|(kind, _)| kind.as_str()),
                meta.check.as_ref().map(|(_, arg)| arg.as_str()),
                meta.game_id.as_deref().or(game_id_of(&body.scope)),
                meta.target_hash.as_deref(),
            ],
        )
        .map_err(backend)?;
        let id = tx.last_insert_rowid();
        insert_evidence(&tx, id, &body.evidence)?;
        for linked in &body.linked {
            tx.execute(
                "INSERT INTO links (record_id, related_id) VALUES (?1, ?2)",
                params![id, linked.0 as i64],
            )
            .map_err(backend)?;
        }
        tx.execute(
            "INSERT INTO records_fts (rowid, context, note, why, topic, error) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                body.context,
                body.note,
                why.as_deref().unwrap_or(""),
                meta.topic.map_or("", Topic::as_str),
                body.error.as_ref().map_or("", RedactedText::as_str)
            ],
        )
        .map_err(backend)?;
        push_history(
            &tx,
            self.clock.now_ms(),
            id,
            ChangeKind::Created,
            &format!("written by the {}", body.source),
            &body.evidence,
        )?;
        tx.commit().map_err(backend)?;

        // A contradiction followed by a new record for the same fingerprint means the
        // world changed. The old record is replaced, not overwritten.
        if let Some(fp) = &body.fingerprint {
            let older = self.ids(
                "SELECT id FROM records WHERE fingerprint = ?1 AND scope = ?2 AND kind = ?3 AND id <> ?4 AND status IN ('active', 'flagged', 'retired')",
                params![fp.as_str(), body.scope.to_db(), body.kind.as_str(), id],
            )?;
            for old in older {
                if self.last_judgement(old)? == Some(ChangeKind::Contradicted) {
                    self.supersede(
                        RecordId(old as u64),
                        RecordId(id as u64),
                        "it was contradicted and then the same situation was recorded again",
                    )?;
                }
            }
        }
        Ok(RecordId(id as u64))
    }
}

impl MemoryStore for SqliteStore {
    fn record(&mut self, body: RecordBody) -> Result<RecordId, MemoryError> {
        let confidence = Confidence::for_source(body.source);
        self.record_with_confidence(body, confidence)
    }

    fn link_outcome(
        &mut self,
        id: RecordId,
        attempted_fix: String,
        outcome: FixOutcome,
        evidence: Vec<Evidence>,
    ) -> Result<(), MemoryError> {
        let attempted_fix = if self.get(id)?.body.scope == Scope::Global {
            sanitize_attempts(&attempted_fix, &self.project_names()?)
        } else {
            Some(attempted_fix)
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "UPDATE records SET attempted_fix = ?1, outcome = ?2, updated_at = ?3 WHERE id = ?4",
            params![
                attempted_fix,
                outcome.as_str(),
                self.clock.now_ms(),
                id.0 as i64
            ],
        )
        .map_err(backend)?;
        insert_evidence(&tx, id.0 as i64, &evidence)?;
        let reason = match &attempted_fix {
            Some(fix) => format!("{outcome}: {}", fix.lines().next().unwrap_or("")),
            None => outcome.to_string(),
        };
        push_history(
            &tx,
            self.clock.now_ms(),
            id.0 as i64,
            ChangeKind::OutcomeLinked,
            &reason,
            &evidence,
        )?;
        tx.commit().map_err(backend)
    }

    fn add_evidence(&mut self, id: RecordId, evidence: Vec<Evidence>) -> Result<(), MemoryError> {
        self.raw(id)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        insert_evidence(&tx, id.0 as i64, &evidence)?;
        push_history(
            &tx,
            self.clock.now_ms(),
            id.0 as i64,
            ChangeKind::EvidenceAdded,
            "seen again",
            &evidence,
        )?;
        tx.commit().map_err(backend)
    }

    fn query(&self, query: &Query) -> Result<Vec<MemoryRecord>, MemoryError> {
        Ok(self
            .search(query)?
            .into_iter()
            .map(|(record, _)| record)
            .collect())
    }

    fn report_prediction(
        &mut self,
        id: RecordId,
        outcome: PredictionOutcome,
        evidence: Vec<Evidence>,
    ) -> Result<MemoryRecord, MemoryError> {
        let record = self.get(id)?;
        let (after, change, confirmed) = match outcome {
            PredictionOutcome::Inconclusive => return Ok(record),
            PredictionOutcome::Confirmed => {
                (record.confidence.confirmed(), ChangeKind::Confirmed, true)
            }
            PredictionOutcome::Contradicted => (
                record.confidence.contradicted(),
                ChangeKind::Contradicted,
                false,
            ),
        };
        let status = if record.status == RecordStatus::Superseded {
            RecordStatus::Superseded
        } else {
            status_for(after)
        };
        let now = self.clock.now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "UPDATE records SET confidence = ?1, confirmations = confirmations + ?2, contradictions = contradictions + ?3, status = ?4, updated_at = ?5, recency_at = CASE WHEN ?2 = 1 THEN ?5 ELSE recency_at END WHERE id = ?6",
            params![
                f64::from(after.value()),
                i64::from(confirmed),
                i64::from(!confirmed),
                status.as_str(),
                now,
                id.0 as i64
            ],
        )
        .map_err(backend)?;
        insert_evidence(&tx, id.0 as i64, &evidence)?;
        push_history(
            &tx,
            self.clock.now_ms(),
            id.0 as i64,
            change,
            &format!(
                "confidence {:.2} to {:.2}",
                record.confidence.value(),
                after.value()
            ),
            &evidence,
        )?;
        if status != record.status {
            let (change, reason) = match status {
                RecordStatus::Flagged => (
                    ChangeKind::Flagged,
                    format!("confidence fell below {}", Confidence::FLAG_BELOW),
                ),
                RecordStatus::Retired => (
                    ChangeKind::Retired,
                    format!("confidence fell below {}", Confidence::RETIRE_BELOW),
                ),
                _ => (
                    ChangeKind::Restored,
                    format!("confidence is back to {:.2}", after.value()),
                ),
            };
            push_history(&tx, self.clock.now_ms(), id.0 as i64, change, &reason, &[])?;
        }
        tx.commit().map_err(backend)?;
        self.get(id)
    }

    fn supersede(&mut self, old: RecordId, new: RecordId, reason: &str) -> Result<(), MemoryError> {
        let reason = self.reason_for(old, reason)?;
        self.raw(new)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "UPDATE records SET status = 'superseded', superseded_by = ?1, updated_at = ?2 WHERE id = ?3",
            params![new.0 as i64, self.clock.now_ms(), old.0 as i64],
        )
        .map_err(backend)?;
        push_history(
            &tx,
            self.clock.now_ms(),
            old.0 as i64,
            ChangeKind::Superseded,
            &format!("superseded by {new}: {reason}"),
            &[],
        )?;
        tx.commit().map_err(backend)
    }

    fn retire(&mut self, id: RecordId, reason: &str) -> Result<(), MemoryError> {
        self.set_status(id, RecordStatus::Retired, ChangeKind::Retired, reason)
    }

    fn history(&self, id: RecordId) -> Result<Vec<HistoryEntry>, MemoryError> {
        self.raw(id)?;
        let mut stmt = self
            .conn
            .prepare(
                "SELECT at, change, reason, evidence FROM history WHERE record_id = ?1 ORDER BY id",
            )
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![id.0 as i64], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(backend)?;
        let mut out = Vec::new();
        for row in rows {
            let (at, change, reason, evidence) = row.map_err(backend)?;
            out.push(HistoryEntry {
                record: id,
                at: to_time(at),
                change: ChangeKind::parse(&change).ok_or_else(|| bad("change", &change))?,
                reason,
                evidence: decode_evidence_list(&evidence),
            });
        }
        Ok(out)
    }

    /// Fixed rules, no model:
    ///
    /// * Duplicates (same kind, fingerprint, scope, and platforms, and for anything but a
    ///   failure the same note) merge into the one with the highest confidence. Evidence
    ///   and counts move over and the others are superseded.
    /// * Lessons for the same fingerprint that say different things conflict. If the best
    ///   leads the next by more than 0.2 the others are flagged. Otherwise all are flagged
    ///   and the next outcome settles it.
    /// * Records below the retire threshold are retired.
    fn consolidate(&mut self) -> Result<ConsolidationReport, MemoryError> {
        let mut report = ConsolidationReport::default();
        let live_ids = self.ids(
            "SELECT id FROM records WHERE status IN ('active', 'flagged') AND fingerprint IS NOT NULL ORDER BY id",
            params![],
        )?;
        let live = self.get_all(live_ids)?;

        let mut groups: BTreeMap<String, Vec<MemoryRecord>> = BTreeMap::new();
        for record in live {
            let body = &record.body;
            let Some(fp) = &body.fingerprint else {
                continue;
            };
            let note = if body.kind == RecordKind::Failure {
                ""
            } else {
                body.note.as_str()
            };
            let key = format!(
                "{}|{}|{}|{}|{}",
                body.kind,
                fp,
                body.scope,
                encode_platforms(&body.platforms),
                note
            );
            groups.entry(key).or_default().push(record);
        }
        for mut group in groups.into_values().filter(|g| g.len() > 1) {
            group.sort_by(|a, b| {
                b.confidence
                    .partial_cmp(&a.confidence)
                    .unwrap_or(Ordering::Equal)
                    .then(a.id.cmp(&b.id))
            });
            let canonical = group[0].id;
            for other in &group[1..] {
                let tx = self
                    .conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(backend)?;
                tx.execute(
                    "INSERT INTO evidence (record_id, kind, value) SELECT ?1, kind, value FROM evidence WHERE record_id = ?2",
                    params![canonical.0 as i64, other.id.0 as i64],
                )
                .map_err(backend)?;
                tx.execute(
                    "UPDATE records SET confirmations = confirmations + ?1, contradictions = contradictions + ?2, updated_at = ?3 WHERE id = ?4",
                    params![
                        i64::from(other.confirmations),
                        i64::from(other.contradictions),
                        self.clock.now_ms(),
                        canonical.0 as i64
                    ],
                )
                .map_err(backend)?;
                push_history(
                    &tx,
                    self.clock.now_ms(),
                    canonical.0 as i64,
                    ChangeKind::Merged,
                    &format!("merged duplicate {}", other.id),
                    &[],
                )?;
                tx.commit().map_err(backend)?;
                self.supersede(other.id, canonical, "merged as a duplicate")?;
                report.merged += 1;
                report.superseded += 1;
            }
        }

        let lesson_ids = self.ids(
            "SELECT id FROM records WHERE kind = 'lesson' AND status = 'active' AND fingerprint IS NOT NULL ORDER BY id",
            params![],
        )?;
        let mut lessons: BTreeMap<String, Vec<MemoryRecord>> = BTreeMap::new();
        for record in self.get_all(lesson_ids)? {
            let body = &record.body;
            let key = format!(
                "{}|{}|{}",
                body.fingerprint.as_ref().map_or("", Fingerprint::as_str),
                body.scope,
                encode_platforms(&body.platforms)
            );
            lessons.entry(key).or_default().push(record);
        }
        for mut group in lessons.into_values().filter(|g| g.len() > 1) {
            group.sort_by(|a, b| {
                b.confidence
                    .partial_cmp(&a.confidence)
                    .unwrap_or(Ordering::Equal)
            });
            let lead = group[0].confidence.value() - group[1].confidence.value();
            let best = group[0].id;
            let to_flag: Vec<RecordId> = if lead > CONFLICT_MARGIN {
                group[1..].iter().map(|r| r.id).collect()
            } else {
                report.conflicts_left_open += 1;
                group.iter().map(|r| r.id).collect()
            };
            for id in to_flag {
                let reason = if id == best {
                    "conflicts with another lesson for the same failure at similar confidence"
                        .to_string()
                } else {
                    format!("conflicts with {best} for the same failure")
                };
                self.set_status(id, RecordStatus::Flagged, ChangeKind::Flagged, &reason)?;
                report.flagged += 1;
            }
        }

        let weak = self.ids(
            "SELECT id FROM records WHERE confidence < ?1 AND status IN ('active', 'flagged') ORDER BY id",
            params![f64::from(Confidence::RETIRE_BELOW)],
        )?;
        for id in weak {
            self.retire(
                RecordId(id as u64),
                "confidence is below the retire threshold",
            )?;
            report.retired += 1;
        }
        Ok(report)
    }
}

impl CrossCheck for SqliteStore {
    fn before_action(&self, action: &ActionDescriptor) -> Result<Briefing, MemoryError> {
        let query = Query {
            text: action.summary.clone(),
            fingerprint: action.fingerprint.clone(),
            scope: Some(action.scope.clone()),
            platform: Some(action.platform),
            ..Query::default()
        };
        self.briefing(&query)
    }

    /// Only exact matches are judged. A record that came back because its words matched
    /// may be about something else, so its confidence is left alone.
    fn after_action(
        &mut self,
        briefing: &Briefing,
        observed: &ObservedOutcome,
    ) -> Result<Vec<CheckResult>, MemoryError> {
        let mut results = Vec::new();
        for item in &briefing.items {
            let same_failure = !observed.succeeded
                && observed.fingerprint.is_some()
                && observed.fingerprint == item.record.body.fingerprint;
            let outcome = if !item.exact {
                PredictionOutcome::Inconclusive
            } else {
                match item.stance {
                    Stance::WarnsOfFailure | Stance::ForbidsApproach => {
                        if same_failure {
                            PredictionOutcome::Confirmed
                        } else if observed.succeeded && observed.had_effect {
                            PredictionOutcome::Contradicted
                        } else {
                            PredictionOutcome::Inconclusive
                        }
                    }
                    Stance::SuggestsFix => {
                        if observed.succeeded {
                            PredictionOutcome::Confirmed
                        } else if same_failure {
                            PredictionOutcome::Contradicted
                        } else {
                            PredictionOutcome::Inconclusive
                        }
                    }
                    Stance::Informs => PredictionOutcome::Inconclusive,
                }
            };
            let status_after = if outcome == PredictionOutcome::Inconclusive {
                item.record.status
            } else {
                self.report_prediction(item.record.id, outcome, observed.evidence.clone())?
                    .status
            };
            results.push(CheckResult {
                record: item.record.id,
                outcome,
                status_after,
            });
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ActionKind, Attempt, FailureCapture, capture_failure, format_attempts, write_lesson,
    };

    fn project() -> Scope {
        Scope::Project("demo".into())
    }

    fn failure(fp: &str, note: &str) -> RecordBody {
        RecordBody {
            kind: RecordKind::Failure,
            source: Source::Runtime,
            scope: project(),
            platforms: vec![PlatformTag::Windows],
            fingerprint: Some(Fingerprint::from_normalized(fp)),
            context: "shell: cargo build".into(),
            error: Some(RedactedText::from_redacted("link.exe not found")),
            note: note.into(),
            attempted_fix: None,
            outcome: FixOutcome::Untried,
            evidence: vec![Evidence::Event(3), Evidence::Run("r1".into())],
            linked: vec![],
            meta: crate::RecordMeta::new(crate::Origin::RuntimeFailure),
        }
    }

    #[test]
    fn v3_fields_round_trip_and_the_reason_is_searchable_and_redacted() {
        let mut store = SqliteStore::in_memory().unwrap();
        let mut body = failure("fp:v3", "Run cargo fmt from the workspace root.");
        body.kind = RecordKind::Decision;
        body.context = "formatting the code".into();
        body.meta = RecordMeta {
            origin: Origin::Decision,
            topic: Some(Topic::Convention),
            slot: Some("cmd.fmt".into()),
            why: Some("rustfmt alone misses edition settings, key sk-abcdefghijklmnop0123".into()),
            paths: vec!["crates/**".into(), "src/*.rs".into()],
            check: Some((CheckKind::CmdInManifest, "cargo fmt".into())),
            game_id: None,
            target_hash: None,
        };
        let id = store.record(body.clone()).unwrap();
        let got = store.get(id).unwrap();
        assert_eq!(got.body.kind, RecordKind::Decision);
        assert_eq!(got.body.meta.origin, Origin::Decision);
        assert_eq!(got.body.meta.topic, Some(Topic::Convention));
        assert_eq!(got.body.meta.slot.as_deref(), Some("cmd.fmt"));
        assert_eq!(got.body.meta.paths, body.meta.paths);
        assert_eq!(got.body.meta.check, body.meta.check);
        let why = got.body.meta.why.unwrap();
        assert!(
            why.starts_with("rustfmt alone misses edition settings"),
            "{why}"
        );
        assert!(!why.contains("abcdefghijklmnop"), "{why}");
        assert_eq!(got.project_id.as_deref(), Some("demo"));
        assert_eq!(
            got.ckey.as_deref(),
            Some(canonical_key(&body.context, &body.note).as_str())
        );
        assert!(!got.pinned);
        let found = store
            .search(&Query {
                text: "edition".into(),
                ..Query::default()
            })
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0.id, id);
        let global = store
            .record(RecordBody {
                scope: Scope::Global,
                ..failure("fp:global", "Install the C++ build tools.")
            })
            .unwrap();
        assert_eq!(store.get(global).unwrap().project_id, None);
    }

    #[test]
    fn records_round_trip_with_evidence_and_history() {
        let mut store = SqliteStore::in_memory().unwrap();
        let id = store
            .record(failure(
                "command:cargo-build:aa",
                "cargo build fails without MSVC",
            ))
            .unwrap();
        let record = store.get(id).unwrap();
        assert_eq!(record.body.note, "cargo build fails without MSVC");
        assert_eq!(record.status, RecordStatus::Active);
        assert_eq!(record.body.evidence.len(), 2);
        assert_eq!(store.history(id).unwrap()[0].change, ChangeKind::Created);
        assert_eq!(store.records_for_run("r1").unwrap().len(), 1);
        assert!(store.records_for_run("other").unwrap().is_empty());
        assert_eq!(
            store.get(RecordId(99)),
            Err(MemoryError::NotFound(RecordId(99)))
        );
    }

    #[test]
    fn a_file_store_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("memory.db");
        let id = {
            let mut store = SqliteStore::open(&path).unwrap();
            store.record(failure("fp", "remember me")).unwrap()
        };
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(store.get(id).unwrap().body.note, "remember me");
        assert_eq!(store.path(), Some(path.as_path()));
    }

    #[test]
    fn search_finds_by_words_and_by_fingerprint_and_respects_scope() {
        let mut store = SqliteStore::in_memory().unwrap();
        let a = store
            .record(failure("fp-a", "linker missing on this machine"))
            .unwrap();
        let mut other_project = failure("fp-b", "linker missing elsewhere");
        other_project.scope = Scope::Project("other".into());
        store.record(other_project).unwrap();
        let mut global = failure("fp-c", "global linker note");
        global.scope = Scope::Global;
        let c = store.record(global).unwrap();

        let by_words = store
            .query(&Query {
                text: "linker".into(),
                scope: Some(project()),
                ..Query::default()
            })
            .unwrap();
        let ids: Vec<RecordId> = by_words.iter().map(|r| r.id).collect();
        assert!(ids.contains(&a) && ids.contains(&c));
        assert_eq!(ids.len(), 2);

        let exact = store
            .search(&Query {
                text: "global".into(),
                fingerprint: Some(Fingerprint::from_normalized("fp-a")),
                ..Query::default()
            })
            .unwrap();
        assert_eq!(exact[0].0.id, a);
        assert!(exact[0].1);
        assert!(!exact[1].1);

        let linux = store
            .query(&Query {
                text: "linker".into(),
                platform: Some(PlatformTag::Linux),
                ..Query::default()
            })
            .unwrap();
        assert!(linux.is_empty());
    }

    #[test]
    fn the_budget_caps_records() {
        let mut store = SqliteStore::in_memory().unwrap();
        for n in 0..12 {
            store
                .record(failure(
                    &format!("fp{n}"),
                    &format!("same words number {n}"),
                ))
                .unwrap();
        }
        let q = Query {
            text: "same words".into(),
            ..Query::default()
        };
        assert_eq!(store.query(&q).unwrap().len(), 8);
        let tight = Query {
            max_tokens: 40,
            ..q
        };
        assert!(store.query(&tight).unwrap().len() < 8);
    }

    #[test]
    fn confirm_and_contradict_move_confidence_and_status() {
        let mut store = SqliteStore::in_memory().unwrap();
        let id = store.record(failure("fp", "n")).unwrap();
        let after = store
            .report_prediction(id, PredictionOutcome::Confirmed, vec![Evidence::Event(9)])
            .unwrap();
        assert!((after.confidence.value() - 0.6).abs() < 1e-6);
        assert_eq!(after.confirmations, 1);
        let fresh = store.record(failure("fp2", "n2")).unwrap();
        let once = store
            .report_prediction(fresh, PredictionOutcome::Contradicted, vec![])
            .unwrap();
        assert_eq!(once.status, RecordStatus::Flagged);
        let twice = store
            .report_prediction(fresh, PredictionOutcome::Contradicted, vec![])
            .unwrap();
        assert_eq!(twice.status, RecordStatus::Retired);
        let changes: Vec<ChangeKind> = store
            .history(fresh)
            .unwrap()
            .into_iter()
            .map(|h| h.change)
            .collect();
        assert_eq!(
            changes,
            [
                ChangeKind::Created,
                ChangeKind::Contradicted,
                ChangeKind::Flagged,
                ChangeKind::Contradicted,
                ChangeKind::Retired
            ]
        );
        let unchanged = store
            .report_prediction(id, PredictionOutcome::Inconclusive, vec![])
            .unwrap();
        assert_eq!(unchanged.confidence, after.confidence);
        assert!(
            store
                .query(&Query::default())
                .unwrap()
                .iter()
                .all(|r| r.id != fresh)
        );
    }

    #[test]
    fn a_contradicted_record_is_superseded_by_a_new_one_for_the_same_failure() {
        let mut store = SqliteStore::in_memory().unwrap();
        let old = store.record(failure("fp", "old belief")).unwrap();
        store
            .report_prediction(old, PredictionOutcome::Contradicted, vec![])
            .unwrap();
        let new = store.record(failure("fp", "new belief")).unwrap();
        let old_now = store.get(old).unwrap();
        assert_eq!(old_now.status, RecordStatus::Superseded);
        assert_eq!(old_now.superseded_by, Some(new));
        assert_eq!(store.get(new).unwrap().status, RecordStatus::Active);
    }

    #[test]
    fn capture_dedupes_and_lessons_link_back() {
        let mut store = SqliteStore::in_memory().unwrap();
        let capture = || FailureCapture {
            scope: project(),
            platform: PlatformTag::Windows,
            fingerprint: Fingerprint::from_normalized("test:cargo-test:1"),
            context: "verify #1: cargo test".into(),
            error: "failing tests: tests::adds".into(),
            note: "tests fail".into(),
            evidence: vec![Evidence::Event(1)],
        };
        let first = capture_failure(&mut store, capture(), &[]).unwrap();
        assert!(matches!(first, crate::Captured::New(_)));
        let again = capture_failure(&mut store, capture(), &[]).unwrap();
        assert_eq!(again, crate::Captured::Repeat(first.id()));
        assert_eq!(store.get(first.id()).unwrap().confirmations, 1);
        let checked = capture_failure(&mut store, capture(), &[first.id()]).unwrap();
        assert_eq!(store.get(checked.id()).unwrap().confirmations, 1);

        let attempts = vec![Attempt {
            key: Some("abcd".into()),
            description: "edit_file src/lib.rs".into(),
        }];
        store
            .link_outcome(
                first.id(),
                format_attempts(&attempts),
                FixOutcome::Worked,
                vec![Evidence::Event(5)],
            )
            .unwrap();
        let failure_record = store.get(first.id()).unwrap();
        let lesson = write_lesson(&mut store, &failure_record, &attempts, vec![]).unwrap();
        let lesson_record = store.get(lesson).unwrap();
        assert_eq!(lesson_record.body.kind, RecordKind::Lesson);
        assert_eq!(lesson_record.body.linked, vec![first.id()]);
        assert_eq!(store.links_of(first.id()).unwrap(), vec![lesson]);
        assert!(lesson_record.body.note.contains("edit_file src/lib.rs"));
        assert_eq!(failure_record.body.outcome, FixOutcome::Worked);
    }

    #[test]
    fn cross_checks_judge_only_exact_matches() {
        let mut store = SqliteStore::in_memory().unwrap();
        let fp = Fingerprint::from_normalized("command:cargo-build:x");
        let id = store
            .record(failure(fp.as_str(), "cargo build fails"))
            .unwrap();
        let action = ActionDescriptor {
            kind: ActionKind::Command,
            summary: "shell: cargo build".into(),
            fingerprint: Some(fp.clone()),
            scope: project(),
            platform: PlatformTag::Windows,
            repeated: true,
        };
        let briefing = store.before_action(&action).unwrap();
        assert_eq!(briefing.items.len(), 1);
        assert!(briefing.items[0].exact);
        assert_eq!(briefing.items[0].stance, Stance::WarnsOfFailure);

        let failed_again = ObservedOutcome {
            succeeded: false,
            had_effect: true,
            fingerprint: Some(fp.clone()),
            evidence: vec![Evidence::Event(20)],
        };
        let results = store.after_action(&briefing, &failed_again).unwrap();
        assert_eq!(results[0].outcome, PredictionOutcome::Confirmed);

        let worked = ObservedOutcome {
            succeeded: true,
            had_effect: true,
            fingerprint: None,
            evidence: vec![],
        };
        let briefing = store.before_action(&action).unwrap();
        let results = store.after_action(&briefing, &worked).unwrap();
        assert_eq!(results[0].outcome, PredictionOutcome::Contradicted);
        assert!(store.get(id).unwrap().confidence.value() < 0.6);

        let loose = ActionDescriptor {
            fingerprint: None,
            ..action
        };
        let briefing = store.before_action(&loose).unwrap();
        assert!(!briefing.items[0].exact);
        let results = store.after_action(&briefing, &worked).unwrap();
        assert_eq!(results[0].outcome, PredictionOutcome::Inconclusive);
    }

    #[test]
    fn confident_failed_attempts_forbid_and_flagged_ones_do_not() {
        let mut store = SqliteStore::in_memory().unwrap();
        let id = store.record(failure("fp", "build fails")).unwrap();
        let tried = format_attempts(&[Attempt {
            key: Some("beef".into()),
            description: "write_file build.rs".into(),
        }]);
        store
            .link_outcome(id, tried, FixOutcome::Failed, vec![])
            .unwrap();
        assert!(
            store
                .forbidding_records(&project(), PlatformTag::Windows)
                .unwrap()
                .is_empty()
        );
        store
            .report_prediction(id, PredictionOutcome::Confirmed, vec![])
            .unwrap();
        let forbidding = store
            .forbidding_records(&project(), PlatformTag::Windows)
            .unwrap();
        assert_eq!(forbidding.len(), 1);
        assert_eq!(stance_for(&forbidding[0]), Stance::ForbidsApproach);
        store
            .report_prediction(id, PredictionOutcome::Contradicted, vec![])
            .unwrap();
        assert!(
            store
                .forbidding_records(&project(), PlatformTag::Windows)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn feedback_survives_reopening_and_ranks_advice_that_helped_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.db");
        let (good, bad) = {
            let mut store = SqliteStore::open(&path).unwrap();
            let good = store
                .record(failure("fp-good", "run cargo clean first"))
                .unwrap();
            let bad = store
                .record(failure("fp-bad", "run cargo clean first too"))
                .unwrap();
            store.note_feedback(good, true, true).unwrap();
            store.note_feedback(good, true, true).unwrap();
            store.note_feedback(bad, true, false).unwrap();
            store.note_feedback(bad, true, false).unwrap();
            // Shown but not followed says nothing either way.
            store.note_feedback(bad, false, true).unwrap();
            (good, bad)
        };
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(
            store.feedback(good).unwrap(),
            Feedback {
                shown: 2,
                helped: 2,
                misled: 0
            }
        );
        assert_eq!(
            store.feedback(bad).unwrap(),
            Feedback {
                shown: 3,
                helped: 0,
                misled: 2
            }
        );
        // The record whose advice helped ranks above the one that misled, even though both
        // carry the same words.
        let ranked = store
            .search(&Query {
                text: "cargo clean".into(),
                ..Query::default()
            })
            .unwrap();
        assert_eq!(
            ranked[0].0.id,
            good,
            "{:?}",
            ranked.iter().map(|r| r.0.id).collect::<Vec<_>>()
        );
        assert_eq!(store.get(good).unwrap().feedback.helped, 2);
        assert_eq!(
            store.feedback(RecordId(999)),
            Err(MemoryError::NotFound(RecordId(999)))
        );
    }

    #[test]
    fn a_store_written_before_the_feedback_columns_still_opens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            // The schema as it was before feedback existed.
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE records (
                   id INTEGER PRIMARY KEY, kind TEXT NOT NULL, source TEXT NOT NULL,
                   scope TEXT NOT NULL, platforms TEXT NOT NULL, fingerprint TEXT,
                   context TEXT NOT NULL, error TEXT, note TEXT NOT NULL, attempted_fix TEXT,
                   outcome TEXT NOT NULL, confidence REAL NOT NULL,
                   confirmations INTEGER NOT NULL DEFAULT 0,
                   contradictions INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL,
                   superseded_by INTEGER REFERENCES records(id),
                   created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
                   recency_at INTEGER NOT NULL);
                 INSERT INTO records (kind, source, scope, platforms, context, note, outcome,
                   confidence, status, created_at, updated_at, recency_at)
                 VALUES ('failure', 'runtime', 'project:demo', 'windows', 'shell: cargo build',
                   'an old note', 'untried', 0.5, 'active', 1, 1, 1);",
            )
            .unwrap();
        }
        let mut store = SqliteStore::open(&path).unwrap();
        let all = store.all(true).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].body.note, "an old note");
        assert_eq!(all[0].feedback, Feedback::default());
        // New records work, and their feedback is kept.
        let id = store.record(failure("fp", "a new note")).unwrap();
        store.note_feedback(id, true, true).unwrap();
        assert_eq!(store.feedback(id).unwrap().helped, 1);
    }

    #[test]
    fn consolidation_merges_settles_conflicts_and_retires() {
        let mut store = SqliteStore::in_memory().unwrap();
        let a = store.record(failure("dup", "first copy")).unwrap();
        let b = store.record(failure("dup", "second copy")).unwrap();
        store
            .report_prediction(b, PredictionOutcome::Confirmed, vec![])
            .unwrap();

        let lesson = |note: &str| RecordBody {
            kind: RecordKind::Lesson,
            note: note.into(),
            fingerprint: Some(Fingerprint::from_normalized("conflict")),
            ..failure("conflict", note)
        };
        let l1 = store.record(lesson("do this")).unwrap();
        let l2 = store.record(lesson("do that")).unwrap();

        let weak = store.record(failure("weak", "weak")).unwrap();
        store
            .report_prediction(weak, PredictionOutcome::Contradicted, vec![])
            .unwrap();
        store
            .report_prediction(weak, PredictionOutcome::Contradicted, vec![])
            .unwrap();

        let report = store.consolidate().unwrap();
        assert_eq!(report.merged, 1);
        assert_eq!(report.conflicts_left_open, 1);
        assert_eq!(report.flagged, 2);
        assert_eq!(store.get(a).unwrap().status, RecordStatus::Superseded);
        assert_eq!(store.get(a).unwrap().superseded_by, Some(b));
        assert_eq!(store.get(l1).unwrap().status, RecordStatus::Flagged);
        assert_eq!(store.get(l2).unwrap().status, RecordStatus::Flagged);
        assert!(store.consolidate().unwrap().is_empty());
    }

    const KINDS: [RecordKind; 7] = [
        RecordKind::Failure,
        RecordKind::Lesson,
        RecordKind::Mistake,
        RecordKind::Win,
        RecordKind::Fact,
        RecordKind::Preference,
        RecordKind::Decision,
    ];

    /// A global body with private details in every field that can hold them.
    fn private_global(kind: RecordKind) -> RecordBody {
        let mut body = failure(
            "fp:g",
            "retry the upload to 10.20.30.40 with password=hunter2x",
        );
        body.kind = kind;
        body.scope = Scope::Global;
        body.context = "uploading /home/someone/build.zip from 10.20.30.41".into();
        body.error = Some(RedactedText::from_redacted(
            "timeout at 2001:db8::1 reading /home/someone/up.log",
        ));
        body.attempted_fix = Some("copied C:\\Users\\someone\\up.log with token=zq9Lm3Xp7".into());
        body.meta.why = Some("the switch at 10.20.30.42 drops token=zq9Lm3Xp7 logins".into());
        body.meta.paths = vec!["src/secret_plan/**".into()];
        body.meta.check = Some((CheckKind::PathExists, "docs/secret_plan.md".into()));
        body
    }

    fn count(store: &SqliteStore, table: &str) -> i64 {
        store
            .conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    fn found(store: &SqliteStore, text: &str) -> Vec<MemoryRecord> {
        let query = Query {
            text: text.into(),
            ..Query::default()
        };
        let hits = store.search(&query).unwrap();
        hits.into_iter().map(|(record, _)| record).collect()
    }

    #[test]
    fn a_global_record_of_any_kind_is_written_sanitized_in_one_step() {
        for kind in KINDS {
            let mut store = SqliteStore::in_memory().unwrap();
            // A row written raw and cleaned up afterwards would trip this.
            store
                .conn
                .execute_batch(
                    "CREATE TEMP TRIGGER no_update BEFORE UPDATE ON main.records
                     BEGIN SELECT RAISE(ABORT, 'rewritten after insertion'); END;",
                )
                .unwrap();
            let id = store.record(private_global(kind)).unwrap();
            let record = store.get(id).unwrap();
            let body = &record.body;
            assert_eq!(body.kind, kind);
            assert_eq!(body.scope, Scope::Global);
            assert_eq!(body.context, "uploading <path> from <ip>");
            assert_eq!(
                body.note,
                "retry the upload to <ip> with password=[redacted]"
            );
            assert_eq!(
                body.meta.why.as_deref(),
                Some("the switch at <ip> drops token=[redacted] logins")
            );
            assert_eq!(
                body.error.as_ref().map(RedactedText::as_str),
                Some("timeout at <ip> reading <path>")
            );
            assert_eq!(
                body.attempted_fix.as_deref(),
                Some("copied <path> with token=[redacted]")
            );
            assert!(body.meta.paths.is_empty());
            assert_eq!(body.meta.check, None);
            assert_eq!(
                record.ckey,
                Some(canonical_key(&body.context, &body.note)),
                "the key is made from the sanitized text"
            );
            assert_eq!(record.confidence, Confidence::for_source(Source::Runtime));

            let indexed: String = store
                .conn
                .query_row(
                    "SELECT context || ' ' || note || ' ' || why || ' ' || error FROM records_fts WHERE rowid = ?1",
                    params![id.0 as i64],
                    |row| row.get(0),
                )
                .unwrap();
            let history = store.history(id).unwrap();
            assert_eq!(history.len(), 1);
            let mut texts = vec![format!("{record:?}"), indexed, format!("{history:?}")];
            for word in ["uploading", "retry", "switch", "timeout"] {
                let hits = found(&store, word);
                assert_eq!(hits.len(), 1, "{word}");
                texts.push(format!("{:?}", hits[0]));
            }
            for raw in [
                "hunter2x",
                "zq9Lm3Xp7",
                "10.20.30",
                "2001:db8",
                "someone",
                "secret_plan",
            ] {
                for text in &texts {
                    assert!(!text.contains(raw), "{raw} in {text}");
                }
            }
            for word in ["hunter2x", "zq9Lm3Xp7", "someone", "db8", "secret_plan"] {
                assert!(found(&store, word).is_empty(), "{word}");
            }
        }
    }

    #[test]
    fn a_global_record_with_no_note_left_is_refused_and_writes_nothing() {
        let mut store = SqliteStore::in_memory().unwrap();
        for kind in KINDS {
            let mut body = private_global(kind);
            body.note = "/home/someone/x 10.20.30.40".into();
            let refused = store
                .record_with_confidence(body, Confidence::new(0.9))
                .unwrap_err()
                .to_string();
            assert!(!refused.contains("someone") && !refused.contains("10.20"));
        }
        for table in ["records", "records_fts", "history", "evidence"] {
            assert_eq!(count(&store, table), 0, "{table}");
        }
    }

    #[test]
    fn project_and_game_records_are_not_sanitized_as_global() {
        let mut store = SqliteStore::in_memory().unwrap();
        for scope in [project(), Scope::Game("g".into())] {
            let mut body = private_global(RecordKind::Lesson);
            body.scope = scope;
            body.meta.why = Some("it is set in /srv/up.toml".into());
            let id = store
                .record_with_confidence(body.clone(), Confidence::new(0.7))
                .unwrap();
            let got = store.get(id).unwrap();
            assert_eq!(got.confidence, Confidence::new(0.7));
            assert_eq!(got.body.context, body.context);
            assert_eq!(got.body.note, body.note);
            assert_eq!(got.body.error, body.error);
            assert_eq!(got.body.attempted_fix, body.attempted_fix);
            assert_eq!(got.body.meta.why, body.meta.why);
            assert_eq!(got.body.meta.paths, body.meta.paths);
            assert_eq!(got.body.meta.check, body.meta.check);
        }
    }

    #[test]
    fn an_outcome_linked_to_a_global_record_is_sanitized() {
        let mut store = SqliteStore::in_memory().unwrap();
        let id = store.record(private_global(RecordKind::Failure)).unwrap();
        let attempt = |key: &str, description: &str| Attempt {
            key: (!key.is_empty()).then(|| key.to_string()),
            description: description.into(),
        };
        let tried = format_attempts(&[
            attempt("0a1b2c", "copied /home/someone/up.log to 10.20.30.44"),
            attempt("", "/home/someone/secret_plan"),
            attempt("3d4e5f", "logged in at 2001:db8::1 with password=hunter2x"),
        ]);
        store
            .link_outcome(id, tried, FixOutcome::Failed, vec![Evidence::Event(4)])
            .unwrap();
        let record = store.get(id).unwrap();
        let fix = record.body.attempted_fix.clone().unwrap();
        // Each attempt keeps its line and its key; the one with nothing left is gone.
        assert_eq!(
            crate::parse_attempts(&fix),
            [
                attempt("0a1b2c", "copied <path> to <ip>"),
                attempt("3d4e5f", "logged in at <ip> with password=[redacted]"),
            ]
        );
        assert_eq!(record.body.outcome, FixOutcome::Failed);
        assert!(record.body.evidence.contains(&Evidence::Event(4)));
        let history = store.history(id).unwrap();
        assert_eq!(
            history.last().unwrap().reason,
            "failed: [0a1b2c] copied <path> to <ip>"
        );

        // With nothing left the outcome is still linked, without a fix.
        store
            .link_outcome(
                id,
                "/home/someone/secret_plan 10.20.30.45".into(),
                FixOutcome::Worked,
                vec![],
            )
            .unwrap();
        let cleared = store.get(id).unwrap();
        assert_eq!(cleared.body.attempted_fix, None);
        assert_eq!(cleared.body.outcome, FixOutcome::Worked);
        let history = store.history(id).unwrap();
        assert_eq!(history.last().unwrap().reason, "worked");

        let hits = found(&store, "uploading");
        assert_eq!(hits.len(), 1);
        for text in [
            format!("{record:?}"),
            format!("{cleared:?}"),
            format!("{hits:?}"),
            format!("{history:?}"),
        ] {
            for raw in ["hunter2x", "10.20.30", "2001:db8", "someone", "secret_plan"] {
                assert!(!text.contains(raw), "{raw} in {text}");
            }
        }
        for word in ["hunter2x", "someone", "secret_plan"] {
            assert!(found(&store, word).is_empty(), "{word}");
        }
    }

    #[test]
    fn a_new_global_record_keeps_its_attempts_apart() {
        let mut store = SqliteStore::in_memory().unwrap();
        let mut body = private_global(RecordKind::Lesson);
        body.attempted_fix = Some("[0a1b] read /home/someone/x\n[2c3d] restarted it".into());
        let id = store.record(body).unwrap();
        assert_eq!(
            store.get(id).unwrap().body.attempted_fix.as_deref(),
            Some("[0a1b] read <path>\n[2c3d] restarted it")
        );
    }

    #[test]
    fn an_outcome_linked_to_a_project_or_game_record_is_stored_as_given() {
        let mut store = SqliteStore::in_memory().unwrap();
        for scope in [project(), Scope::Game("g".into())] {
            let mut body = failure("fp:o", "it needs the log");
            body.scope = scope;
            let id = store.record(body).unwrap();
            let fix = "copied /srv/up.log to 10.20.30.44\nthen  waited";
            store
                .link_outcome(id, fix.into(), FixOutcome::Failed, vec![])
                .unwrap();
            let record = store.get(id).unwrap();
            assert_eq!(record.body.attempted_fix.as_deref(), Some(fix));
            assert_eq!(
                store.history(id).unwrap().last().unwrap().reason,
                "failed: copied /srv/up.log to 10.20.30.44"
            );
        }
    }
}
