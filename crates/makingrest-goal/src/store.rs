//! The task store: one SQLite file with every run's goal contract, task list, saved state,
//! claims, and checkpoints. The event log says what happened. This store says where a run
//! stands, so `makingrest resume` can pick it up after a kill.

use crate::replay::{LoggedRun, read_runs};
use crate::title::{clean_title, read_title};
use crate::{GoalContract, LedgerItem, RequirementStatus, Verifier};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Checkpoints kept per run.
pub const CHECKPOINTS_KEPT: usize = 20;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS runs (
  run_id TEXT PRIMARY KEY,
  goal TEXT NOT NULL,
  contract TEXT NOT NULL,
  workdir TEXT NOT NULL,
  project TEXT NOT NULL,
  model TEXT NOT NULL,
  settings TEXT NOT NULL,
  status TEXT NOT NULL,
  detail TEXT,
  state TEXT NOT NULL DEFAULT '{}',
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  title TEXT
);
CREATE TABLE IF NOT EXISTS tasks (
  run_id TEXT NOT NULL REFERENCES runs(run_id),
  task_id INTEGER NOT NULL,
  description TEXT NOT NULL,
  verifier TEXT NOT NULL,
  status TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  last_output TEXT,
  verified_event INTEGER,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (run_id, task_id)
);
CREATE TABLE IF NOT EXISTS claims (
  id INTEGER PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES runs(run_id),
  step INTEGER NOT NULL,
  event_seq INTEGER NOT NULL,
  summary TEXT NOT NULL,
  result TEXT
);
CREATE TABLE IF NOT EXISTS checkpoints (
  id INTEGER PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES runs(run_id),
  task_id INTEGER,
  at INTEGER NOT NULL,
  event_seq INTEGER NOT NULL,
  snapshot TEXT NOT NULL,
  git_commit TEXT
);
CREATE TABLE IF NOT EXISTS requirements (
  run_id TEXT NOT NULL REFERENCES runs(run_id),
  requirement_id INTEGER NOT NULL,
  status TEXT NOT NULL,
  note TEXT,
  evidence_event INTEGER,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (run_id, requirement_id)
);
CREATE TABLE IF NOT EXISTS check_updates (
  run_id TEXT NOT NULL REFERENCES runs(run_id),
  event_seq INTEGER NOT NULL,
  task_id INTEGER NOT NULL,
  step INTEGER NOT NULL,
  old_verifier TEXT NOT NULL,
  new_verifier TEXT NOT NULL,
  reason TEXT NOT NULL,
  at INTEGER NOT NULL,
  PRIMARY KEY (run_id, event_seq)
);
PRAGMA user_version = 1;
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreError(pub String);

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "task store error: {}", self.0)
    }
}

impl std::error::Error for StoreError {}

fn db(e: rusqlite::Error) -> StoreError {
    StoreError(e.to_string())
}

fn json_error(e: serde_json::Error) -> StoreError {
    StoreError(format!("stored JSON is not valid: {e}"))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Running,
    /// Every check passed, and the finish audit matched every requirement to evidence.
    Verified,
    /// The person accepted the run as it was. An executor's run without checks ends this
    /// way too, for its planner to look at.
    Finished,
    /// The model says it is done, but nothing proves all of it: there were no checks, or
    /// requirements are left without evidence. The person can accept or resume it.
    NeedsReview,
    /// A budget ran out, the model stopped calling tools, or the context could not be
    /// made small enough. Can be resumed.
    Stopped,
    /// The escalation ladder reached its last rung. Can be resumed after a person adds a
    /// note.
    Stuck,
    /// The model kept failing.
    Failed,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Verified => "verified",
            RunStatus::Finished => "finished",
            RunStatus::NeedsReview => "needs_review",
            RunStatus::Stopped => "stopped",
            RunStatus::Stuck => "stuck",
            RunStatus::Failed => "failed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "running" => RunStatus::Running,
            "verified" => RunStatus::Verified,
            "finished" => RunStatus::Finished,
            "needs_review" => RunStatus::NeedsReview,
            "stopped" => RunStatus::Stopped,
            "stuck" => RunStatus::Stuck,
            "failed" => RunStatus::Failed,
            _ => return None,
        })
    }

    /// The status for the `end` label of a `run_ended` event. The run did end, so a label
    /// this version does not know counts as stopped, which can be resumed.
    pub fn from_end(label: &str) -> Self {
        match label {
            "verified" => RunStatus::Verified,
            "finished" => RunStatus::Finished,
            "needs_review" => RunStatus::NeedsReview,
            "stuck" => RunStatus::Stuck,
            "model_failed" => RunStatus::Failed,
            // stopped, step_budget, wall_clock, model_stopped, context_exhausted
            _ => RunStatus::Stopped,
        }
    }

    /// Verified and finished runs are over. Anything else can be resumed.
    pub fn is_done(self) -> bool {
        matches!(self, RunStatus::Verified | RunStatus::Finished)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Open,
    Verified,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Open => "open",
            TaskStatus::Verified => "verified",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "open" => Some(TaskStatus::Open),
            "verified" => Some(TaskStatus::Verified),
            _ => None,
        }
    }
}

/// A check from the contract and where it stands.
#[derive(Debug, Clone, PartialEq)]
pub struct Task {
    pub id: u32,
    pub description: String,
    pub verifier: Verifier,
    pub status: TaskStatus,
    /// Times the check ran and failed.
    pub attempts: u32,
    pub last_output: Option<String>,
    /// Event log sequence number of the passing check.
    pub verified_event: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunRecord {
    pub run_id: String,
    /// The name a person gave the run, shown in place of its goal.
    pub title: Option<String>,
    pub contract: GoalContract,
    pub workdir: PathBuf,
    pub project: String,
    pub model: String,
    /// Run options that resume needs, such as the compaction limit.
    pub settings: Value,
    pub status: RunStatus,
    pub detail: Option<String>,
    /// The supervisor's saved state after the last completed step.
    pub state: Value,
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
}

/// The model's claim that the goal is met, and what the checks said about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub id: u64,
    pub step: u32,
    pub event_seq: u64,
    pub summary: String,
    /// `accepted`, `rejected`, `needs_review`, `superseded` when the person had already
    /// asked for more, or None while the checks have not finished.
    pub result: Option<String>,
}

/// A check that was changed while the run went, with why. Serialized, it is the data of the
/// `check_updated` event; the event's own number and time are filled in from the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckUpdate {
    pub task: u32,
    pub step: u32,
    pub old: Verifier,
    pub new: Verifier,
    pub reason: String,
    #[serde(skip)]
    pub event_seq: u64,
    #[serde(skip)]
    pub at_ms: u64,
}

impl CheckUpdate {
    /// The change in a line, for the planner and the person.
    pub fn describe(&self) -> String {
        format!(
            "check #{} was changed from {} to {}. Why: {}",
            self.task,
            self.old.describe(),
            self.new.describe(),
            self.reason
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Checkpoint {
    pub id: u64,
    /// The check that passed, or None for the starting point of the run.
    pub task: Option<u32>,
    pub at: SystemTime,
    pub event_seq: u64,
    pub snapshot: Value,
    pub git_commit: Option<String>,
}

fn to_time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64)
}

/// Deletes one run and its child rows within an open transaction.
fn delete_run_in(tx: &rusqlite::Transaction<'_>, run_id: &str) -> Result<bool, StoreError> {
    tx.execute("DELETE FROM claims WHERE run_id = ?1", params![run_id])
        .map_err(db)?;
    tx.execute("DELETE FROM checkpoints WHERE run_id = ?1", params![run_id])
        .map_err(db)?;
    tx.execute("DELETE FROM tasks WHERE run_id = ?1", params![run_id])
        .map_err(db)?;
    tx.execute(
        "DELETE FROM requirements WHERE run_id = ?1",
        params![run_id],
    )
    .map_err(db)?;
    tx.execute(
        "DELETE FROM check_updates WHERE run_id = ?1",
        params![run_id],
    )
    .map_err(db)?;
    let removed = tx
        .execute("DELETE FROM runs WHERE run_id = ?1", params![run_id])
        .map_err(db)?;
    Ok(removed > 0)
}

pub struct TaskStore {
    conn: Connection,
    path: Option<PathBuf>,
}

impl fmt::Debug for TaskStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TaskStore")
    }
}

impl TaskStore {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .map_err(|e| StoreError(format!("{}: {e}", parent.display())))?;
        }
        let conn = match Self::open_clean(path)? {
            Some(conn) => conn,
            None => {
                // One process recovers the store. Others wait, then open what it made.
                let _lock = Self::lock_recovery(path)?;
                match Self::open_clean(path)? {
                    Some(conn) => conn,
                    None => return Self::recover(path),
                }
            }
        };
        // Write-ahead logging lets an executor in another process write while this one
        // reads and writes. It sticks to the file, so this only does work the first time.
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(db)?;
        let mut store = Self::init(conn)?;
        store.path = Some(path.to_path_buf());
        Ok(store)
    }

    /// Opens the database file, or answers None when it has to be recovered: it is
    /// damaged, or it is missing or empty while a backup or event logs still tell of runs.
    fn open_clean(path: &Path) -> Result<Option<Connection>, StoreError> {
        if !path.exists() && Self::has_records(path) {
            return Ok(None);
        }
        let conn = Connection::open(path).map_err(db)?;
        let integrity: Result<String, _> =
            conn.query_row("PRAGMA integrity_check", [], |row| row.get(0));
        if integrity.as_deref() != Ok("ok") {
            return Ok(None);
        }
        let has_runs: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'runs')",
                [],
                |row| row.get(0),
            )
            .map_err(db)?;
        Ok((has_runs || !Self::has_records(path)).then_some(conn))
    }

    /// Whether anything beside the database can say which runs there were.
    fn has_records(path: &Path) -> bool {
        path.with_extension("bak").is_file()
            || Self::runs_dir(path)
                .and_then(|dir| std::fs::read_dir(dir).ok())
                .is_some_and(|entries| {
                    entries
                        .flatten()
                        .any(|entry| entry.path().join("events.jsonl").is_file())
                })
    }

    fn runs_dir(path: &Path) -> Option<PathBuf> {
        path.parent().map(|state_dir| state_dir.join("runs"))
    }

    /// Held while the store is recovered. The system lets go of it if the process dies.
    fn lock_recovery(path: &Path) -> Result<std::fs::File, StoreError> {
        let lock_path = path.with_extension("recovery.lock");
        let failed = |e| StoreError(format!("{}: {e}", lock_path.display()));
        let file = std::fs::File::create(&lock_path).map_err(failed)?;
        match file.lock() {
            Err(e) if e.kind() != std::io::ErrorKind::Unsupported => Err(failed(e)),
            _ => Ok(file),
        }
    }

    fn backup_clean(&self) -> Result<(), StoreError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
        let temp = path.with_extension(format!(
            "bak.{}.{}.tmp",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let backup = path.with_extension("bak");
        let result = (|| {
            self.conn
                .backup(rusqlite::MAIN_DB, &temp, rusqlite::backup::NO_PROGRESS)
                .map_err(db)?;
            let check = Connection::open(&temp).map_err(db)?;
            let integrity: Result<String, _> =
                check.query_row("PRAGMA integrity_check", [], |row| row.get(0));
            if integrity.as_deref() != Ok("ok") {
                return Err(StoreError(
                    "the database backup failed its integrity check".into(),
                ));
            }
            drop(check);
            std::fs::rename(&temp, &backup)
                .map_err(|e| StoreError(format!("could not finish the database backup: {e}")))
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(temp);
        }
        result
    }

    fn sidecar(path: &Path, suffix: &str) -> PathBuf {
        let mut path = path.as_os_str().to_os_string();
        path.push(suffix);
        PathBuf::from(path)
    }

    /// Makes the store again from its backup and the event logs. The new database is built
    /// beside the old one and moved into place whole, so a recovery that is cut off starts
    /// over at the next open.
    fn recover(path: &Path) -> Result<Self, StoreError> {
        let backup = path.with_extension("bak");
        let fresh = path.with_extension("recovering");
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let left = Self::sidecar(&fresh, suffix);
            if left.exists() {
                std::fs::remove_file(&left)
                    .map_err(|e| StoreError(format!("{}: {e}", left.display())))?;
            }
        }
        if backup.is_file() {
            let clean = Connection::open(&backup).ok().is_some_and(|conn| {
                conn.query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))
                    .as_deref()
                    == Ok("ok")
            });
            if clean {
                std::fs::copy(&backup, &fresh).map_err(|e| {
                    StoreError(format!("could not restore the clean database backup: {e}"))
                })?;
            }
        }
        let conn = Connection::open(&fresh).map_err(db)?;
        // Everything in the one file, so it can be moved.
        conn.pragma_update(None, "journal_mode", "DELETE")
            .map_err(db)?;
        let mut store = Self::init(conn)?;
        if let Some(runs_dir) = Self::runs_dir(path) {
            store.rebuild_from_events(&runs_dir)?;
        }
        drop(store);

        // The old files are kept. A log left behind by a database that is gone moves too,
        // or SQLite would replay it into the new one.
        let corrupt = path.with_extension(format!("corrupt-{}", now_ms()));
        for suffix in ["", "-wal", "-shm"] {
            let old = Self::sidecar(path, suffix);
            if old.exists() {
                std::fs::rename(&old, Self::sidecar(&corrupt, suffix)).map_err(|e| {
                    StoreError(format!("could not preserve the corrupt database: {e}"))
                })?;
            }
        }
        std::fs::rename(&fresh, path)
            .map_err(|e| StoreError(format!("could not put the recovered database back: {e}")))?;
        let conn = Connection::open(path).map_err(db)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(db)?;
        let mut store = Self::init(conn)?;
        store.path = Some(path.to_path_buf());
        store.backup_clean()?;
        Ok(store)
    }

    /// Adds the runs the event logs tell of that the store does not have, and gives each
    /// run the outcome its log ends with. A run whose log has no end was cut off: it is
    /// added as running, as a kill leaves it, so it can be resumed.
    fn rebuild_from_events(&mut self, runs_dir: &Path) -> Result<(), StoreError> {
        let runs = read_runs(runs_dir);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        for (run_id, logged) in &runs {
            Self::rebuild_run(&tx, run_id, logged)?;
            // The name in the run's folder is newer than the one in a backup. An executor
            // inside its planner's process has no folder, and a file that cannot be read
            // says nothing.
            let run_dir = runs_dir.join(run_id);
            if run_dir.is_dir()
                && let Ok(title) = read_title(&run_dir)
            {
                Self::put_title(&tx, run_id, title.as_deref())?;
            }
        }
        tx.commit().map_err(db)
    }

    fn rebuild_run(tx: &Connection, run_id: &str, logged: &LoggedRun) -> Result<(), StoreError> {
        let stored: Option<String> = tx
            .query_row(
                "SELECT status FROM runs WHERE run_id = ?1",
                params![run_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db)?;
        match (&stored, &logged.end) {
            (None, _) => Self::insert_logged_run(tx, run_id, logged)?,
            // The backup was taken before the run ended.
            (Some(stored), Some((status, _))) if stored != status.as_str() => {}
            // It may still be from before a check was changed.
            _ => return Self::apply_logged_check_updates(tx, run_id, logged),
        }
        Self::apply_logged_check_updates(tx, run_id, logged)?;
        Self::apply_logged_outcome(tx, run_id, logged)?;
        Self::apply_logged_ledger(tx, run_id, logged)
    }

    fn apply_logged_check_updates(
        conn: &Connection,
        run_id: &str,
        logged: &LoggedRun,
    ) -> Result<(), StoreError> {
        for update in &logged.check_updates {
            Self::apply_check_update(conn, run_id, update)?;
        }
        Ok(())
    }

    /// Puts a changed check in the contract and the task list, open again, and keeps the
    /// change in the history. Returns false, with nothing done, when the history has it
    /// already or the run has no such check.
    fn apply_check_update(
        conn: &Connection,
        run_id: &str,
        update: &CheckUpdate,
    ) -> Result<bool, StoreError> {
        let stored: Option<String> = conn
            .query_row(
                "SELECT contract FROM runs WHERE run_id = ?1",
                params![run_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db)?;
        let Some(stored) = stored else {
            return Ok(false);
        };
        let mut contract: GoalContract = serde_json::from_str(&stored).map_err(json_error)?;
        let Some(criterion) = contract.criteria.iter_mut().find(|c| c.id == update.task) else {
            return Ok(false);
        };
        let new = serde_json::to_string(&update.new).map_err(json_error)?;
        let added = conn
            .execute(
                "INSERT OR IGNORE INTO check_updates (run_id, event_seq, task_id, step, old_verifier, new_verifier, reason, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    run_id,
                    update.event_seq as i64,
                    update.task,
                    update.step,
                    serde_json::to_string(&update.old).map_err(json_error)?,
                    new,
                    update.reason,
                    update.at_ms as i64
                ],
            )
            .map_err(db)?;
        if added == 0 {
            return Ok(false);
        }
        criterion.replace(update.new.clone());
        conn.execute(
            "UPDATE tasks SET description = ?1, verifier = ?2, status = 'open', verified_event = NULL, last_output = NULL, updated_at = ?3 WHERE run_id = ?4 AND task_id = ?5",
            params![criterion.description, new, update.at_ms as i64, run_id, update.task],
        )
        .map_err(db)?;
        conn.execute(
            "UPDATE runs SET contract = ?1 WHERE run_id = ?2",
            params![
                serde_json::to_string(&contract).map_err(json_error)?,
                run_id
            ],
        )
        .map_err(db)?;
        Ok(true)
    }

    fn apply_logged_outcome(
        conn: &Connection,
        run_id: &str,
        logged: &LoggedRun,
    ) -> Result<(), StoreError> {
        let at = logged.updated_ms.unwrap_or_else(now_ms);
        let (status, detail) = match &logged.end {
            Some((status, detail)) => (*status, detail.as_deref()),
            None => (RunStatus::Running, None),
        };
        conn.execute(
            "UPDATE runs SET status = ?1, detail = ?2, updated_at = ?3 WHERE run_id = ?4",
            params![status.as_str(), detail, at, run_id],
        )
        .map_err(db)?;
        for (task_id, check) in &logged.checks {
            let status = match check.verified_event {
                Some(_) => TaskStatus::Verified,
                None => TaskStatus::Open,
            };
            conn.execute(
                "UPDATE tasks SET status = ?1, attempts = ?2, last_output = ?3, verified_event = ?4, updated_at = ?5 WHERE run_id = ?6 AND task_id = ?7",
                params![
                    status.as_str(),
                    check.attempts,
                    check.last_output,
                    check.verified_event.map(|seq| seq as i64),
                    at,
                    run_id,
                    task_id
                ],
            )
            .map_err(db)?;
        }
        Ok(())
    }

    /// Puts back the ledger a log tells of. Requirements derived after the run started, as
    /// on a resume of an older run, are not in its first event, so they come from here.
    fn apply_logged_ledger(
        conn: &Connection,
        run_id: &str,
        logged: &LoggedRun,
    ) -> Result<(), StoreError> {
        if logged.requirements.is_array()
            && let Ok(requirements) = serde_json::from_value(logged.requirements.clone())
        {
            let stored: String = conn
                .query_row(
                    "SELECT contract FROM runs WHERE run_id = ?1",
                    params![run_id],
                    |row| row.get(0),
                )
                .map_err(db)?;
            let mut contract: GoalContract = serde_json::from_str(&stored).map_err(json_error)?;
            contract.requirements = requirements;
            conn.execute(
                "UPDATE runs SET contract = ?1 WHERE run_id = ?2",
                params![
                    serde_json::to_string(&contract).map_err(json_error)?,
                    run_id
                ],
            )
            .map_err(db)?;
        }
        let at = logged.updated_ms.unwrap_or_else(now_ms);
        for (id, item) in &logged.ledger {
            Self::put_requirement(
                conn,
                run_id,
                *id,
                item.status,
                item.note.as_deref(),
                item.evidence_event,
                at,
            )?;
        }
        Ok(())
    }

    fn put_requirement(
        conn: &Connection,
        run_id: &str,
        id: u32,
        status: RequirementStatus,
        note: Option<&str>,
        evidence_event: Option<u64>,
        at: i64,
    ) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO requirements (run_id, requirement_id, status, note, evidence_event, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (run_id, requirement_id) DO UPDATE SET status = ?3, note = ?4, evidence_event = ?5, updated_at = ?6",
            params![
                run_id,
                id,
                status.as_str(),
                note,
                evidence_event.map(|seq| seq as i64),
                at
            ],
        )
        .map_err(db)?;
        Ok(())
    }

    fn insert_logged_run(
        conn: &Connection,
        run_id: &str,
        logged: &LoggedRun,
    ) -> Result<(), StoreError> {
        let data = &logged.started;
        let goal = data["goal"].as_str().unwrap_or_default();
        let mut contract = data
            .get("contract")
            .and_then(|value| serde_json::from_value::<GoalContract>(value.clone()).ok())
            .unwrap_or_else(|| {
                GoalContract::new(
                    goal,
                    data["max_steps"].as_u64().unwrap_or(50) as u32,
                    data["max_wall_secs"].as_u64().unwrap_or(1800),
                )
            });
        if contract.criteria.is_empty() {
            for check in data["checks"].as_array().into_iter().flatten() {
                if let Some(command) = check.as_str() {
                    contract.add_command(command, 0);
                }
            }
        }
        let settings = data
            .get("settings")
            .filter(|value| value.is_object())
            .cloned()
            .unwrap_or_else(|| {
                serde_json::json!({
                    "project": data["project"],
                    "project_id": data["project_id"],
                    "compact_at_tokens": data["compact_at_tokens"],
                    "context_window": data["context_window"],
                    "verify_timeout_secs": 60,
                    "git_checkpoints": false,
                    "desktop": data["desktop"].is_object().then(|| serde_json::json!({
                        "scope": {
                            "approvals": data["desktop"]["scope"],
                            "allow_control": data["desktop"]["allow_control"],
                        }
                    })),
                    "judge_spec": data["judge"],
                    "research": data["research"],
                    "model_spec": data["model"],
                    "executor_spec": data["executor"],
                    "executor_of": data["executor_of"],
                    "game_id": data["game_id"],
                    "game_dir": data["game_dir"],
                    "workbench": data["profile"].is_object().then(|| serde_json::json!({
                        "mode": data["profile"]["mode"],
                        "profile": {
                            "schema": 1,
                            "mode": data["profile"]["mode"],
                            "engine": data["profile"]["engine"],
                            "anti_cheat": data["profile"]["anti_cheat"],
                            "target_kind": data["profile"]["target_kind"],
                            "capabilities": data["profile"]["capabilities"],
                            "re_tools": data["profile"]["re_tools"],
                            "helper_commands": data["profile"]["helper_commands"],
                            "notes": [],
                        },
                    })),
                })
            });
        Self::insert_run(
            conn,
            run_id,
            &contract,
            Path::new(data["workdir"].as_str().unwrap_or(".")),
            data["project"].as_str().unwrap_or("recovered"),
            data["model"].as_str().unwrap_or("recovered"),
            &settings,
            logged.started_ms.unwrap_or_else(now_ms),
        )
    }

    pub fn in_memory() -> Result<Self, StoreError> {
        Self::init(Connection::open_in_memory().map_err(db)?)
    }

    fn init(conn: Connection) -> Result<Self, StoreError> {
        conn.busy_timeout(Duration::from_secs(5)).map_err(db)?;
        conn.execute_batch(SCHEMA).map_err(db)?;
        Self::add_title_column(&conn)?;
        Ok(Self { conn, path: None })
    }

    /// Stores made before runs could be named have no column for it.
    fn add_title_column(conn: &Connection) -> Result<(), StoreError> {
        let there = || -> Result<bool, StoreError> {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('runs') WHERE name = 'title')",
                [],
                |row| row.get(0),
            )
            .map_err(db)
        };
        if there()? {
            return Ok(());
        }
        match conn.execute("ALTER TABLE runs ADD COLUMN title TEXT", []) {
            Ok(_) => Ok(()),
            // Another process opened the same store and added it first.
            Err(_) if there()? => Ok(()),
            Err(e) => Err(db(e)),
        }
    }

    /// Writes a new run and its task list.
    pub fn create_run(
        &mut self,
        run_id: &str,
        contract: &GoalContract,
        workdir: &Path,
        project: &str,
        model: &str,
        settings: &Value,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        Self::insert_run(
            &tx,
            run_id,
            contract,
            workdir,
            project,
            model,
            settings,
            now_ms(),
        )?;
        tx.commit().map_err(db)?;
        self.backup_clean()?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_run(
        conn: &Connection,
        run_id: &str,
        contract: &GoalContract,
        workdir: &Path,
        project: &str,
        model: &str,
        settings: &Value,
        now: i64,
    ) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO runs (run_id, goal, contract, workdir, project, model, settings, status, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'running', ?8, ?8)",
            params![
                run_id,
                contract.goal,
                serde_json::to_string(contract).map_err(json_error)?,
                workdir.to_string_lossy(),
                project,
                model,
                settings.to_string(),
                now
            ],
        )
        .map_err(db)?;
        for criterion in &contract.criteria {
            conn.execute(
                "INSERT INTO tasks (run_id, task_id, description, verifier, status, updated_at) VALUES (?1, ?2, ?3, ?4, 'open', ?5)",
                params![
                    run_id,
                    criterion.id,
                    criterion.description,
                    serde_json::to_string(&criterion.verifier).map_err(json_error)?,
                    now
                ],
            )
            .map_err(db)?;
        }
        Ok(())
    }

    /// Every run id in the store, newest first. Used together with the run folders to
    /// catch rows whose folder is already gone.
    pub fn run_ids(&self) -> Result<Vec<String>, StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT run_id FROM runs ORDER BY created_at DESC, run_id DESC")
            .map_err(db)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(db)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db)
    }

    /// Deletes one run's tasks, claims, checkpoints, and run row in one transaction.
    /// Returns whether a run row was present.
    pub fn delete_run(&mut self, run_id: &str) -> Result<bool, StoreError> {
        let tx = self.conn.transaction().map_err(db)?;
        let removed = delete_run_in(&tx, run_id)?;
        tx.commit().map_err(db)?;
        Ok(removed)
    }

    /// Deletes several runs in one transaction. Returns how many run rows were removed.
    pub fn delete_runs(&mut self, run_ids: &[String]) -> Result<usize, StoreError> {
        let tx = self.conn.transaction().map_err(db)?;
        let mut removed = 0usize;
        for id in run_ids {
            if delete_run_in(&tx, id)? {
                removed += 1;
            }
        }
        tx.commit().map_err(db)?;
        Ok(removed)
    }

    pub fn run(&self, run_id: &str) -> Result<Option<RunRecord>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT contract, workdir, project, model, settings, status, detail, state, created_at, updated_at, title FROM runs WHERE run_id = ?1",
                params![run_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, i64>(8)?,
                        row.get::<_, i64>(9)?,
                        row.get::<_, Option<String>>(10)?,
                    ))
                },
            )
            .optional()
            .map_err(db)?;
        let Some((
            contract,
            workdir,
            project,
            model,
            settings,
            status,
            detail,
            state,
            created,
            updated,
            title,
        )) = row
        else {
            return Ok(None);
        };
        Ok(Some(RunRecord {
            run_id: run_id.to_string(),
            title,
            contract: serde_json::from_str(&contract).map_err(json_error)?,
            workdir: PathBuf::from(workdir),
            project,
            model,
            settings: serde_json::from_str(&settings).map_err(json_error)?,
            status: RunStatus::parse(&status)
                .ok_or_else(|| StoreError(format!("unknown run status `{status}`")))?,
            detail,
            state: serde_json::from_str(&state).map_err(json_error)?,
            created_at: to_time(created),
            updated_at: to_time(updated),
        }))
    }

    pub fn set_run_status(
        &self,
        run_id: &str,
        status: RunStatus,
        detail: Option<&str>,
    ) -> Result<(), StoreError> {
        self.conn
            .execute(
                "UPDATE runs SET status = ?1, detail = ?2, updated_at = ?3 WHERE run_id = ?4",
                params![status.as_str(), detail, now_ms(), run_id],
            )
            .map_err(db)?;
        self.backup_clean()?;
        Ok(())
    }

    pub fn save_state(&self, run_id: &str, state: &Value) -> Result<(), StoreError> {
        self.conn
            .execute(
                "UPDATE runs SET state = ?1, updated_at = ?2 WHERE run_id = ?3",
                params![state.to_string(), now_ms(), run_id],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Names a run, or with None or an empty name lets it go by its goal again. Nothing
    /// else about the run changes, so this is safe while a process is running it. Returns
    /// the name as it was kept.
    pub fn save_title(
        &self,
        run_id: &str,
        title: Option<&str>,
    ) -> Result<Option<String>, StoreError> {
        let title = title.and_then(clean_title);
        Self::put_title(&self.conn, run_id, title.as_deref())?;
        Ok(title)
    }

    fn put_title(conn: &Connection, run_id: &str, title: Option<&str>) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE runs SET title = ?1 WHERE run_id = ?2",
            params![title, run_id],
        )
        .map_err(db)?;
        Ok(())
    }

    /// Replaces the stored settings, for example when the person changes the executor.
    pub fn save_settings(&self, run_id: &str, settings: &Value) -> Result<(), StoreError> {
        self.conn
            .execute(
                "UPDATE runs SET settings = ?1, updated_at = ?2 WHERE run_id = ?3",
                params![settings.to_string(), now_ms(), run_id],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Replaces the folder the run works in, when a resume names another one.
    pub fn save_workdir(&self, run_id: &str, workdir: &Path) -> Result<(), StoreError> {
        self.conn
            .execute(
                "UPDATE runs SET workdir = ?1, updated_at = ?2 WHERE run_id = ?3",
                params![workdir.to_string_lossy(), now_ms(), run_id],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Replaces the stored contract, for example when a resume sets a new step limit.
    pub fn save_contract(&self, run_id: &str, contract: &Value) -> Result<(), StoreError> {
        self.conn
            .execute(
                "UPDATE runs SET contract = ?1, updated_at = ?2 WHERE run_id = ?3",
                params![contract.to_string(), now_ms(), run_id],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Changes a check of a run and keeps the change in the run's history. The event that
    /// logged it names it, so the same change is never made twice. Returns whether it was
    /// made now.
    pub fn update_check(&mut self, run_id: &str, update: &CheckUpdate) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let made = Self::apply_check_update(&tx, run_id, update)?;
        tx.commit().map_err(db)?;
        if made {
            self.backup_clean()?;
        }
        Ok(made)
    }

    /// Every change made to the run's checks, oldest first.
    pub fn check_updates(&self, run_id: &str) -> Result<Vec<CheckUpdate>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT task_id, step, old_verifier, new_verifier, reason, event_seq, at FROM check_updates WHERE run_id = ?1 ORDER BY event_seq",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(params![run_id], |row| {
                Ok((
                    row.get::<_, u32>(0)?,
                    row.get::<_, u32>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            })
            .map_err(db)?;
        let mut updates = Vec::new();
        for row in rows {
            let (task, step, old, new, reason, event_seq, at) = row.map_err(db)?;
            updates.push(CheckUpdate {
                task,
                step,
                old: serde_json::from_str(&old).map_err(json_error)?,
                new: serde_json::from_str(&new).map_err(json_error)?,
                reason,
                event_seq: event_seq as u64,
                at_ms: at as u64,
            });
        }
        Ok(updates)
    }

    pub fn tasks(&self, run_id: &str) -> Result<Vec<Task>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT task_id, description, verifier, status, attempts, last_output, verified_event FROM tasks WHERE run_id = ?1 ORDER BY task_id",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(params![run_id], |row| {
                Ok((
                    row.get::<_, u32>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, u32>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                ))
            })
            .map_err(db)?;
        let mut tasks = Vec::new();
        for row in rows {
            let (id, description, verifier, status, attempts, last_output, verified_event) =
                row.map_err(db)?;
            tasks.push(Task {
                id,
                description,
                verifier: serde_json::from_str(&verifier).map_err(json_error)?,
                status: TaskStatus::parse(&status)
                    .ok_or_else(|| StoreError(format!("unknown task status `{status}`")))?,
                attempts,
                last_output,
                verified_event: verified_event.map(|seq| seq as u64),
            });
        }
        Ok(tasks)
    }

    pub fn set_task_status(
        &self,
        run_id: &str,
        task_id: u32,
        status: TaskStatus,
        verified_event: Option<u64>,
    ) -> Result<(), StoreError> {
        self.conn
            .execute(
                "UPDATE tasks SET status = ?1, verified_event = ?2, updated_at = ?3 WHERE run_id = ?4 AND task_id = ?5",
                params![
                    status.as_str(),
                    verified_event.map(|seq| seq as i64),
                    now_ms(),
                    run_id,
                    task_id
                ],
            )
            .map_err(db)?;
        Ok(())
    }

    /// The run's requirements and where each stands, in the order of the contract. One the
    /// store has no row for is open.
    pub fn requirements(&self, run_id: &str) -> Result<Vec<LedgerItem>, StoreError> {
        let Some(run) = self.run(run_id)? else {
            return Ok(Vec::new());
        };
        let mut stmt = self
            .conn
            .prepare(
                "SELECT status, note, evidence_event FROM requirements WHERE run_id = ?1 AND requirement_id = ?2",
            )
            .map_err(db)?;
        let mut items = Vec::new();
        for requirement in run.contract.requirements {
            let row = stmt
                .query_row(params![run_id, requirement.id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                })
                .optional()
                .map_err(db)?;
            let (status, note, event) = match row {
                Some((status, note, event)) => (
                    RequirementStatus::parse(&status).ok_or_else(|| {
                        StoreError(format!("unknown requirement status `{status}`"))
                    })?,
                    note,
                    event,
                ),
                None => (RequirementStatus::Open, None, None),
            };
            items.push(LedgerItem {
                requirement,
                status,
                note,
                evidence_event: event.map(|seq| seq as u64),
            });
        }
        Ok(items)
    }

    /// Records where a requirement stands, with what proved it or why it is open.
    pub fn set_requirement(
        &self,
        run_id: &str,
        id: u32,
        status: RequirementStatus,
        note: Option<&str>,
        evidence_event: Option<u64>,
    ) -> Result<(), StoreError> {
        Self::put_requirement(
            &self.conn,
            run_id,
            id,
            status,
            note,
            evidence_event,
            now_ms(),
        )
    }

    /// Counts a failed check and keeps the end of its output.
    pub fn note_failed_check(
        &self,
        run_id: &str,
        task_id: u32,
        output: &str,
    ) -> Result<(), StoreError> {
        self.conn
            .execute(
                "UPDATE tasks SET attempts = attempts + 1, last_output = ?1, updated_at = ?2 WHERE run_id = ?3 AND task_id = ?4",
                params![output, now_ms(), run_id, task_id],
            )
            .map_err(db)?;
        Ok(())
    }

    pub fn record_claim(
        &self,
        run_id: &str,
        step: u32,
        event_seq: u64,
        summary: &str,
    ) -> Result<u64, StoreError> {
        self.conn
            .execute(
                "INSERT INTO claims (run_id, step, event_seq, summary) VALUES (?1, ?2, ?3, ?4)",
                params![run_id, step, event_seq as i64, summary],
            )
            .map_err(db)?;
        Ok(self.conn.last_insert_rowid() as u64)
    }

    pub fn settle_claim(&self, claim_id: u64, result: &str) -> Result<(), StoreError> {
        self.conn
            .execute(
                "UPDATE claims SET result = ?1 WHERE id = ?2",
                params![result, claim_id as i64],
            )
            .map_err(db)?;
        Ok(())
    }

    /// The newest claim whose checks never finished, which is what a kill during the
    /// checks leaves behind.
    pub fn open_claim(&self, run_id: &str) -> Result<Option<Claim>, StoreError> {
        self.conn
            .query_row(
                "SELECT id, step, event_seq, summary, result FROM claims WHERE run_id = ?1 AND result IS NULL ORDER BY id DESC LIMIT 1",
                params![run_id],
                |row| {
                    Ok(Claim {
                        id: row.get::<_, i64>(0)? as u64,
                        step: row.get(1)?,
                        event_seq: row.get::<_, i64>(2)? as u64,
                        summary: row.get(3)?,
                        result: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(db)
    }

    /// Adds a checkpoint and keeps only the newest `CHECKPOINTS_KEPT` of the run, plus
    /// the newest one with a git commit.
    pub fn add_checkpoint(
        &self,
        run_id: &str,
        task: Option<u32>,
        event_seq: u64,
        snapshot: &Value,
        git_commit: Option<&str>,
    ) -> Result<u64, StoreError> {
        self.conn
            .execute(
                "INSERT INTO checkpoints (run_id, task_id, at, event_seq, snapshot, git_commit) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    run_id,
                    task,
                    now_ms(),
                    event_seq as i64,
                    snapshot.to_string(),
                    git_commit
                ],
            )
            .map_err(db)?;
        let id = self.conn.last_insert_rowid() as u64;
        // Only the newest checkpoints are read back, and the newest one with a commit is
        // what a rollback goes to. Older ones are dropped so a long run does not keep
        // hundreds of full state snapshots.
        self.conn
            .execute(
                "DELETE FROM checkpoints WHERE run_id = ?1
                   AND id NOT IN (SELECT id FROM checkpoints WHERE run_id = ?1 ORDER BY id DESC LIMIT ?2)
                   AND id IS NOT (SELECT MAX(id) FROM checkpoints WHERE run_id = ?1 AND git_commit IS NOT NULL)",
                params![run_id, CHECKPOINTS_KEPT as i64],
            )
            .map_err(db)?;
        Ok(id)
    }

    /// Checkpoints in the order they were taken.
    pub fn checkpoints(&self, run_id: &str) -> Result<Vec<Checkpoint>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, task_id, at, event_seq, snapshot, git_commit FROM checkpoints WHERE run_id = ?1 ORDER BY id",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(params![run_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<u32>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })
            .map_err(db)?;
        let mut out = Vec::new();
        for row in rows {
            let (id, task, at, seq, snapshot, git_commit) = row.map_err(db)?;
            out.push(Checkpoint {
                id: id as u64,
                task,
                at: to_time(at),
                event_seq: seq as u64,
                snapshot: serde_json::from_str(&snapshot).map_err(json_error)?,
                git_commit,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn contract() -> GoalContract {
        let mut c = GoalContract::new("make the tests pass", 50, 600);
        c.add_command("cargo test", 0);
        c.add_command("cargo clippy", 0);
        c
    }

    #[test]
    fn two_processes_can_write_to_one_store_at_once() {
        // A planner and its executors each hold a connection to the same file.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.db");
        TaskStore::open(&path).unwrap();
        let writers: Vec<_> = (0..2)
            .map(|w| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let mut store = TaskStore::open(&path).unwrap();
                    for i in 0..40 {
                        let id = format!("w{w}-r{i}");
                        store
                            .create_run(
                                &id,
                                &contract(),
                                Path::new("/work"),
                                "demo",
                                "fake",
                                &json!({}),
                            )
                            .unwrap();
                        store
                            .set_run_status(&id, RunStatus::Stopped, Some("done"))
                            .unwrap();
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let store = TaskStore::open(&path).unwrap();
        assert!(store.run("w0-r39").unwrap().is_some());
        assert!(store.run("w1-r39").unwrap().is_some());
    }

    #[test]
    fn a_clean_backup_restores_committed_runs_after_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.db");
        let mut store = TaskStore::open(&path).unwrap();
        store
            .create_run(
                "kept-run",
                &contract(),
                dir.path(),
                "project",
                "model",
                &json!({}),
            )
            .unwrap();
        drop(store);
        let backup = Connection::open(path.with_extension("bak")).unwrap();
        assert_eq!(
            backup.query_row("SELECT COUNT(*) FROM runs", [], |row| row.get::<_, i64>(0)),
            Ok(1)
        );
        drop(backup);
        std::fs::write(&path, vec![0u8; 8192]).unwrap();
        let store = TaskStore::open(&path).unwrap();
        assert!(store.run("kept-run").unwrap().is_some());
    }

    #[test]
    fn a_corrupt_store_is_rebuilt_from_event_logs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.db");
        let run_dir = dir.path().join("runs").join("run-1");
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::write(
            run_dir.join("events.jsonl"),
            serde_json::to_string(&json!({
                "seq": 0,
                "kind": "run_started",
                "data": {
                    "goal": "make a cheat",
                    "model": "fake:planner",
                    "executor": "fake:executor",
                    "workdir": "H:\\gmod stuff",
                    "project": "gmod stuff",
                    "project_id": "project-1",
                    "max_steps": 100,
                    "max_wall_secs": 600,
                    "checks": [],
                    "desktop": {
                        "backend": "windows",
                        "allow_control": true,
                        "scope": [{"kind": "full_desktop"}],
                    },
                    "profile": {
                        "mode": "internal",
                        "engine": "unknown",
                        "anti_cheat": "unknown",
                        "target_kind": "unknown",
                        "capabilities": [],
                        "re_tools": ["re_probe"],
                        "helper_commands": ["target"],
                    },
                }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(&path, vec![0u8; 8192]).unwrap();
        let store = TaskStore::open(&path).unwrap();
        let run = store.run("run-1").unwrap().unwrap();
        // Its log has no end, so it was cut off and stands as a killed run does.
        assert_eq!(run.status, RunStatus::Running);
        assert_eq!(run.contract.goal, "make a cheat");
        assert_eq!(run.contract.max_steps, 100);
        assert_eq!(run.settings["model_spec"], "fake:planner");
        assert_eq!(run.settings["workbench"]["mode"], "internal");
        assert_eq!(run.settings["workbench"]["profile"]["schema"], 1);
        assert_eq!(run.settings["verify_timeout_secs"], 60);
        assert_eq!(run.settings["git_checkpoints"], false);
        assert_eq!(run.settings["desktop"]["scope"]["allow_control"], true);
        assert_eq!(
            run.settings["desktop"]["scope"]["approvals"][0]["kind"],
            "full_desktop"
        );
        assert!(path.with_extension("bak").is_file());
        assert!(
            dir.path()
                .join("runs")
                .join("run-1")
                .join("events.jsonl")
                .is_file()
        );
    }

    fn started(goal: &str) -> Value {
        json!({
            "goal": goal,
            "contract": contract(),
            "settings": {"compact_at": 1000},
            "model": "fake",
            "workdir": "/work",
            "project": "demo",
        })
    }

    fn check(task: u32, passed: bool) -> Value {
        json!({"task": task, "passed": passed, "output": format!("check {task}")})
    }

    /// An executor's event as its planner logs it.
    fn wrapped(number: u32, kind: &str, data: Value) -> (&'static str, Value) {
        (
            "executor",
            json!({"executor": number, "kind": kind, "data": data}),
        )
    }

    fn write_log(state: &Path, run_id: &str, events: &[(&str, Value)]) {
        let dir = state.join("runs").join(run_id);
        std::fs::create_dir_all(&dir).unwrap();
        let text: String = events
            .iter()
            .enumerate()
            .map(|(seq, (kind, data))| {
                let at_ms = 1_000 + seq;
                format!(
                    "{}\n",
                    json!({"seq": seq, "at_ms": at_ms, "kind": kind, "data": data})
                )
            })
            .collect();
        std::fs::write(dir.join("events.jsonl"), text).unwrap();
    }

    /// A planner cut off with one executor done, one stuck, and one still working.
    fn write_planner_log(state: &Path) {
        write_log(
            state,
            "plan",
            &[
                ("run_started", started("the whole goal")),
                wrapped(1, "run_started", started("first piece")),
                wrapped(1, "verification", check(1, false)),
                wrapped(1, "verification", check(1, true)),
                wrapped(1, "verification", check(2, true)),
                wrapped(
                    1,
                    "run_ended",
                    json!({"end": "verified", "detail": "did it"}),
                ),
                wrapped(2, "run_started", started("second piece")),
                wrapped(
                    2,
                    "run_ended",
                    json!({"end": "stuck", "detail": "no way on"}),
                ),
                wrapped(3, "run_started", started("third piece")),
                wrapped(3, "verification", check(1, false)),
            ],
        );
    }

    fn assert_planner_rebuilt(store: &TaskStore) {
        let run = |id: &str| store.run(id).unwrap().unwrap();
        assert_eq!(run("plan").status, RunStatus::Running);
        let done = run("plan-x1");
        assert_eq!(done.status, RunStatus::Verified);
        assert_eq!(done.detail.as_deref(), Some("did it"));
        assert_eq!(done.contract, contract());
        assert_eq!(done.settings["compact_at"], 1000);
        assert_eq!(done.created_at, to_time(1_001));
        assert_eq!(done.updated_at, to_time(1_005));
        let tasks = store.tasks("plan-x1").unwrap();
        assert!(tasks.iter().all(|t| t.status == TaskStatus::Verified));
        assert_eq!(tasks[0].attempts, 1);
        assert_eq!(tasks[0].verified_event, Some(3));
        assert_eq!(run("plan-x2").status, RunStatus::Stuck);
        let cut_off = run("plan-x3");
        assert_eq!(cut_off.status, RunStatus::Running);
        assert!(!cut_off.status.is_done());
        assert_eq!(cut_off.detail, None);
        assert_eq!(
            store.tasks("plan-x3").unwrap()[0].last_output.as_deref(),
            Some("check 1")
        );
    }

    #[test]
    fn a_missing_or_malformed_store_gets_each_executors_outcome_from_the_planners_log() {
        for damage in [None, Some(vec![0u8; 8192]), Some(Vec::new())] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("goals.db");
            write_planner_log(dir.path());
            if let Some(bytes) = damage {
                std::fs::write(&path, bytes).unwrap();
            }
            assert_planner_rebuilt(&TaskStore::open(&path).unwrap());
            // It is an ordinary store from here on.
            let store = TaskStore::open(&path).unwrap();
            store
                .set_run_status("plan", RunStatus::Finished, None)
                .unwrap();
            drop(store);
            let store = TaskStore::open(&path).unwrap();
            assert_eq!(
                store.run("plan").unwrap().unwrap().status,
                RunStatus::Finished
            );
        }
    }

    fn title_of(store: &TaskStore, id: &str) -> Option<String> {
        store.run(id).unwrap().unwrap().title
    }

    #[test]
    fn a_title_changes_nothing_else_about_its_run_or_any_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.db");
        write_planner_log(dir.path());
        let store = TaskStore::open(&path).unwrap();
        // One run is still going and the other has ended.
        for (id, status) in [("plan", RunStatus::Running), ("plan-x2", RunStatus::Stuck)] {
            let before = store.run(id).unwrap().unwrap();
            assert_eq!((before.status, &before.title), (status, &None));
            let kept = store.save_title(id, Some("  Меню 🎯 メニュー \n")).unwrap();
            assert_eq!(kept.as_deref(), Some("Меню 🎯 メニュー"));
            let mut after = store.run(id).unwrap().unwrap();
            assert_eq!(after.title.take(), kept);
            assert_eq!(after, before);
        }
        store.save_title("plan", Some("Only this one")).unwrap();
        assert_eq!(title_of(&store, "plan").as_deref(), Some("Only this one"));
        assert_eq!(
            title_of(&store, "plan-x2").as_deref(),
            Some("Меню 🎯 メニュー")
        );
        assert_eq!(title_of(&store, "plan-x1"), None);

        let long = store.save_title("plan", Some(&"é".repeat(400))).unwrap();
        assert_eq!(long.unwrap().chars().count(), crate::TITLE_MAX);
        // Going on with the run, in another process, keeps its name.
        store.save_title("plan", Some("Kept")).unwrap();
        drop(store);
        let store = TaskStore::open(&path).unwrap();
        store
            .set_run_status("plan", RunStatus::Stopped, None)
            .unwrap();
        store
            .set_run_status("plan", RunStatus::Running, None)
            .unwrap();
        assert_eq!(title_of(&store, "plan").as_deref(), Some("Kept"));
        assert_eq!(store.save_title("plan", Some("  ")).unwrap(), None);
        assert_eq!(title_of(&store, "plan"), None);
    }

    #[test]
    fn a_store_from_before_titles_gets_the_column_and_keeps_its_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.db");
        write_planner_log(dir.path());
        drop(TaskStore::open(&path).unwrap());
        let old = Connection::open(&path).unwrap();
        old.execute_batch("ALTER TABLE runs DROP COLUMN title")
            .unwrap();
        drop(old);
        let store = TaskStore::open(&path).unwrap();
        assert_planner_rebuilt(&store);
        assert_eq!(title_of(&store, "plan"), None);
        store.save_title("plan", Some("Named")).unwrap();
        drop(store);
        let store = TaskStore::open(&path).unwrap();
        assert_eq!(title_of(&store, "plan").as_deref(), Some("Named"));
    }

    #[test]
    fn a_rebuilt_store_takes_titles_from_the_run_folders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.db");
        write_planner_log(dir.path());
        write_log(
            dir.path(),
            "other",
            &[("run_started", started("another goal"))],
        );
        let folder = dir.path().join("runs").join("plan");
        crate::write_title(&folder, Some("Меню 🎯")).unwrap();
        let store = TaskStore::open(&path).unwrap();
        assert_planner_rebuilt(&store);
        assert_eq!(title_of(&store, "plan").as_deref(), Some("Меню 🎯"));
        assert_eq!(
            store.run("plan").unwrap().unwrap().contract.goal,
            contract().goal
        );
        for other in ["plan-x1", "other"] {
            assert_eq!(title_of(&store, other), None, "{other}");
        }
        drop(store);

        // Renamed since the backup was taken, then given its goal back.
        for title in [Some("Newer"), None] {
            assert!(path.with_extension("bak").is_file());
            crate::write_title(&folder, title).unwrap();
            std::fs::write(&path, vec![0u8; 8192]).unwrap();
            let store = TaskStore::open(&path).unwrap();
            assert_eq!(title_of(&store, "plan").as_deref(), title);
        }
    }

    #[test]
    fn rebuilding_again_gives_the_same_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.db");
        write_planner_log(dir.path());
        let shown = |store: &TaskStore| -> Vec<(RunRecord, Vec<Task>)> {
            store
                .run_ids()
                .unwrap()
                .iter()
                .map(|id| (store.run(id).unwrap().unwrap(), store.tasks(id).unwrap()))
                .collect()
        };
        let first = shown(&TaskStore::open(&path).unwrap());
        assert_eq!(first.len(), 4);
        // Once over the backup, once from the logs alone, and once more in place.
        std::fs::write(&path, vec![0u8; 8192]).unwrap();
        assert_eq!(shown(&TaskStore::open(&path).unwrap()), first);
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(path.with_extension("bak")).unwrap();
        let mut store = TaskStore::open(&path).unwrap();
        assert_eq!(shown(&store), first);
        store.rebuild_from_events(&dir.path().join("runs")).unwrap();
        assert_eq!(shown(&store), first);
    }

    #[test]
    fn every_logged_end_is_restored_and_a_resume_after_it_reopens_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let ends = [
            ("verified", RunStatus::Verified),
            ("finished", RunStatus::Finished),
            ("stuck", RunStatus::Stuck),
            ("model_failed", RunStatus::Failed),
            ("stopped", RunStatus::Stopped),
            ("step_budget", RunStatus::Stopped),
            ("wall_clock", RunStatus::Stopped),
            ("model_stopped", RunStatus::Stopped),
            ("context_exhausted", RunStatus::Stopped),
        ];
        for (end, _) in ends {
            let ended = ("run_ended", json!({"end": end, "detail": null}));
            write_log(
                dir.path(),
                end,
                &[("run_started", started("g")), ended.clone()],
            );
            write_log(
                dir.path(),
                &format!("{end}-resumed"),
                &[
                    ("run_started", started("g")),
                    ended,
                    ("run_resumed", json!({"session": 2})),
                ],
            );
        }
        let store = TaskStore::open(&dir.path().join("goals.db")).unwrap();
        for (end, status) in ends {
            assert_eq!(store.run(end).unwrap().unwrap().status, status, "{end}");
            let resumed = store.run(&format!("{end}-resumed")).unwrap().unwrap();
            assert_eq!(resumed.status, RunStatus::Running, "{end}");
        }
    }

    #[test]
    fn a_rebuilt_run_works_in_the_folder_its_last_resume_named() {
        let dir = tempfile::tempdir().unwrap();
        write_log(
            dir.path(),
            "moved",
            &[
                ("run_started", started("g")),
                ("run_resumed", json!({"workdir": "/moved"})),
                ("run_resumed", json!({"session": 3})),
            ],
        );
        write_log(dir.path(), "kept", &[("run_started", started("g"))]);
        let store = TaskStore::open(&dir.path().join("goals.db")).unwrap();
        let workdir = |id: &str| store.run(id).unwrap().unwrap().workdir;
        assert_eq!(workdir("moved"), Path::new("/moved"));
        assert_eq!(workdir("kept"), Path::new("/work"));
        store.save_workdir("kept", Path::new("/other")).unwrap();
        assert_eq!(workdir("kept"), Path::new("/other"));
        assert_eq!(workdir("moved"), Path::new("/moved"));
    }

    #[test]
    fn a_damaged_line_does_not_hide_how_a_run_ended() {
        let dir = tempfile::tempdir().unwrap();
        write_log(
            dir.path(),
            "r1",
            &[
                ("run_started", started("g")),
                ("run_ended", json!({"end": "verified"})),
            ],
        );
        let log = dir.path().join("runs").join("r1").join("events.jsonl");
        let text = std::fs::read_to_string(&log).unwrap();
        let (first, last) = text.split_once('\n').unwrap();
        let mut bytes = format!("{first}\n{{\"kind\":\"verification\",\n").into_bytes();
        bytes.extend(b"\xff\xfe\n");
        bytes.extend(last.as_bytes());
        // Cut off while the next event was written.
        bytes.extend(b"{\"seq\":2,\"at_ms\":5,\"kind\":\"run_resu");
        std::fs::write(&log, bytes).unwrap();
        let store = TaskStore::open(&dir.path().join("goals.db")).unwrap();
        assert_eq!(
            store.run("r1").unwrap().unwrap().status,
            RunStatus::Verified
        );
    }

    #[test]
    fn an_executors_own_log_counts_over_the_planners_copy() {
        let dir = tempfile::tempdir().unwrap();
        write_log(
            dir.path(),
            "plan",
            &[
                ("run_started", started("g")),
                wrapped(1, "run_started", started("piece")),
            ],
        );
        write_log(
            dir.path(),
            "plan-x1",
            &[
                ("run_started", started("piece")),
                ("run_ended", json!({"end": "verified"})),
            ],
        );
        let store = TaskStore::open(&dir.path().join("goals.db")).unwrap();
        assert_eq!(
            store.run("plan-x1").unwrap().unwrap().status,
            RunStatus::Verified
        );
        assert_eq!(
            store.run("plan").unwrap().unwrap().status,
            RunStatus::Running
        );
    }

    #[test]
    fn a_backup_from_before_a_run_ended_is_brought_up_to_its_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.db");
        let mut store = TaskStore::open(&path).unwrap();
        for id in ["done", "going"] {
            store
                .create_run(
                    id,
                    &contract(),
                    Path::new("/work"),
                    "demo",
                    "fake",
                    &json!({}),
                )
                .unwrap();
        }
        drop(store);
        write_log(
            dir.path(),
            "done",
            &[
                ("run_started", started("g")),
                ("verification", check(1, true)),
                ("verification", check(2, true)),
                ("run_ended", json!({"end": "verified"})),
            ],
        );
        write_log(dir.path(), "going", &[("run_started", started("g"))]);
        std::fs::remove_file(&path).unwrap();
        let store = TaskStore::open(&path).unwrap();
        assert_eq!(
            store.run("done").unwrap().unwrap().status,
            RunStatus::Verified
        );
        let tasks = store.tasks("done").unwrap();
        assert!(tasks.iter().all(|t| t.status == TaskStatus::Verified));
        assert_eq!(
            store.run("going").unwrap().unwrap().status,
            RunStatus::Running
        );
    }

    #[test]
    fn processes_that_find_the_store_missing_together_all_see_the_rebuilt_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.db");
        write_planner_log(dir.path());
        let openers: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || {
                    assert_planner_rebuilt(&TaskStore::open(&path).unwrap());
                })
            })
            .collect();
        for opener in openers {
            opener.join().unwrap();
        }
    }

    #[test]
    fn runs_and_tasks_round_trip() {
        let mut store = TaskStore::in_memory().unwrap();
        store
            .create_run(
                "r1",
                &contract(),
                Path::new("/work"),
                "demo",
                "fake",
                &json!({"compact_at": 1000}),
            )
            .unwrap();
        let run = store.run("r1").unwrap().unwrap();
        assert_eq!(run.contract, contract());
        assert_eq!(run.status, RunStatus::Running);
        assert_eq!(run.settings["compact_at"], 1000);
        assert!(store.run("missing").unwrap().is_none());

        let tasks = store.tasks("r1").unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].status, TaskStatus::Open);
        store.note_failed_check("r1", 1, "1 test failed").unwrap();
        store
            .set_task_status("r1", 2, TaskStatus::Verified, Some(17))
            .unwrap();
        let tasks = store.tasks("r1").unwrap();
        assert_eq!(tasks[0].attempts, 1);
        assert_eq!(tasks[0].last_output.as_deref(), Some("1 test failed"));
        assert_eq!(tasks[1].status, TaskStatus::Verified);
        assert_eq!(tasks[1].verified_event, Some(17));

        store.save_state("r1", &json!({"steps": 4})).unwrap();
        store
            .set_run_status("r1", RunStatus::Stuck, Some("same failure three times"))
            .unwrap();
        let run = store.run("r1").unwrap().unwrap();
        assert_eq!(run.state["steps"], 4);
        assert_eq!(run.status, RunStatus::Stuck);
        assert!(!run.status.is_done());
    }

    #[test]
    fn the_requirement_ledger_is_kept_with_the_run_and_deleted_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.db");
        let mut contract = contract();
        contract.goal = "Build it. It must survive a map change.".into();
        contract.ensure_requirements();
        let mut store = TaskStore::open(&path).unwrap();
        store
            .create_run("r1", &contract, dir.path(), "demo", "fake", &json!({}))
            .unwrap();
        assert!(
            store
                .requirements("r1")
                .unwrap()
                .iter()
                .all(|item| item.status == RequirementStatus::Open)
        );
        store
            .set_requirement("r1", 1, RequirementStatus::Open, Some("no proof"), None)
            .unwrap();
        store
            .set_requirement("r1", 1, RequirementStatus::Met, Some("C1"), Some(9))
            .unwrap();
        drop(store);

        let mut store = TaskStore::open(&path).unwrap();
        let ledger = store.requirements("r1").unwrap();
        assert_eq!(ledger.len(), 2);
        assert_eq!(ledger[0].status, RequirementStatus::Met);
        assert_eq!(ledger[0].note.as_deref(), Some("C1"));
        assert_eq!(ledger[0].evidence_event, Some(9));
        assert_eq!(ledger[1].status, RequirementStatus::Open);
        assert_eq!(ledger[1].requirement.text, "It must survive a map change");
        assert!(store.delete_run("r1").unwrap());
        assert!(store.requirements("r1").unwrap().is_empty());
    }

    #[test]
    fn a_rebuilt_store_has_the_ledger_and_the_review_outcome_from_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let mut with_ledger = contract();
        with_ledger.goal = "Build it. It must survive a map change.".into();
        with_ledger.ensure_requirements();
        let audit = json!({"action": "audit", "items": [
            {"id": 1, "status": "met", "note": "C1", "evidence_event": 4},
            {"id": 2, "status": "open", "note": "never tried"},
        ]});
        let mut data = started("g");
        data["contract"] = json!(with_ledger);
        write_log(
            dir.path(),
            "new",
            &[
                ("run_started", data),
                ("requirements", audit.clone()),
                (
                    "run_ended",
                    json!({"end": "needs_review", "detail": "look"}),
                ),
            ],
        );
        // An older run, whose requirements were derived when it was resumed.
        write_log(
            dir.path(),
            "old",
            &[
                ("run_started", started("g")),
                ("run_resumed", json!({})),
                (
                    "requirements",
                    json!({"action": "derived", "requirements": with_ledger.requirements}),
                ),
                ("requirements", audit),
            ],
        );
        let store = TaskStore::open(&dir.path().join("goals.db")).unwrap();
        let new = store.run("new").unwrap().unwrap();
        assert_eq!(new.status, RunStatus::NeedsReview);
        assert!(!new.status.is_done());
        assert_eq!(
            store.run("old").unwrap().unwrap().status,
            RunStatus::Running
        );
        for id in ["new", "old"] {
            let ledger = store.requirements(id).unwrap();
            assert_eq!(ledger.len(), 2, "{id}");
            assert_eq!(ledger[0].status, RequirementStatus::Met);
            assert_eq!(ledger[0].evidence_event, Some(4));
            assert_eq!(ledger[1].note.as_deref(), Some("never tried"));
        }
    }

    fn exits(command: &str) -> Verifier {
        Verifier::Command {
            command: command.into(),
            expect_exit: 0,
        }
    }

    fn update(task: u32, old: &str, new: &str, event_seq: u64) -> CheckUpdate {
        CheckUpdate {
            task,
            step: 4,
            old: exits(old),
            new: exits(new),
            reason: "the package was renamed".into(),
            event_seq,
            at_ms: 1_000 + event_seq,
        }
    }

    #[test]
    fn a_changed_check_is_open_again_and_every_change_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.db");
        let mut contract = contract();
        contract.criteria[1].description = "no lint".into();
        let mut store = TaskStore::open(&path).unwrap();
        store
            .create_run("r1", &contract, dir.path(), "demo", "fake", &json!({}))
            .unwrap();
        store.note_failed_check("r1", 1, "no such package").unwrap();
        store
            .set_task_status("r1", 2, TaskStatus::Verified, Some(5))
            .unwrap();
        let changes = [
            update(1, "cargo test", "cargo test -p a", 7),
            update(1, "cargo test -p a", "cargo test -p b", 9),
            update(2, "cargo clippy", "cargo clippy -p b", 10),
        ];
        for change in &changes {
            assert!(store.update_check("r1", change).unwrap());
        }
        // The same event is not applied twice, and an unknown check changes nothing.
        assert!(!store.update_check("r1", &changes[0]).unwrap());
        assert!(!store.update_check("r1", &update(9, "a", "b", 11)).unwrap());
        assert!(!store.update_check("none", &changes[0]).unwrap());
        drop(store);

        let mut store = TaskStore::open(&path).unwrap();
        assert_eq!(store.check_updates("r1").unwrap(), changes);
        let tasks = store.tasks("r1").unwrap();
        assert_eq!(tasks[0].verifier, exits("cargo test -p b"));
        assert_eq!(tasks[0].description, "`cargo test -p b` exits with 0");
        assert_eq!((tasks[0].attempts, &tasks[0].last_output), (1, &None));
        // A description someone wrote stays.
        assert_eq!(tasks[1].description, "no lint");
        assert_eq!(tasks[1].status, TaskStatus::Open);
        assert_eq!(tasks[1].verified_event, None);
        let stored = store.run("r1").unwrap().unwrap().contract;
        assert_eq!(stored.criteria[0].verifier, tasks[0].verifier);
        assert_eq!(stored.criteria[1].verifier, tasks[1].verifier);
        assert!(store.delete_run("r1").unwrap());
        assert!(store.check_updates("r1").unwrap().is_empty());
    }

    #[test]
    fn a_rebuilt_store_has_the_changed_checks_and_their_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.db");
        let changed = json!({"task": 1, "step": 4, "old": exits("cargo test"),
            "new": exits("cargo test -p b"), "reason": "the package was renamed", "passes_now": false});
        let already = json!({"task": 2, "passed": true, "already_passing": true});
        // One the backup knows from before the change, and one only its planner's log has.
        let mut store = TaskStore::open(&path).unwrap();
        store
            .create_run("r1", &contract(), dir.path(), "demo", "fake", &json!({}))
            .unwrap();
        drop(store);
        write_log(
            dir.path(),
            "r1",
            &[
                ("run_started", started("g")),
                ("verification", check(1, true)),
                ("check_updated", changed.clone()),
            ],
        );
        write_log(
            dir.path(),
            "plan",
            &[
                ("run_started", started("g")),
                wrapped(1, "run_started", started("piece")),
                wrapped(1, "verification", already),
                wrapped(1, "check_updated", changed),
                wrapped(1, "verification", check(1, true)),
                wrapped(1, "run_ended", json!({"end": "finished"})),
            ],
        );
        std::fs::remove_file(&path).unwrap();
        let store = TaskStore::open(&path).unwrap();
        for (id, seq, status) in [
            ("r1", 2, TaskStatus::Open),
            ("plan-x1", 3, TaskStatus::Verified),
        ] {
            let history = store.check_updates(id).unwrap();
            assert_eq!(
                history,
                [update(1, "cargo test", "cargo test -p b", seq)],
                "{id}"
            );
            let tasks = store.tasks(id).unwrap();
            assert_eq!(tasks[0].verifier, exits("cargo test -p b"), "{id}");
            assert_eq!(tasks[0].status, status, "{id}");
            // Passing before any work did not verify the other.
            assert_eq!(tasks[1].status, TaskStatus::Open, "{id}");
        }
    }

    #[test]
    fn claims_and_checkpoints_are_kept() {
        let mut store = TaskStore::in_memory().unwrap();
        store
            .create_run(
                "r1",
                &contract(),
                Path::new("/work"),
                "demo",
                "fake",
                &json!({}),
            )
            .unwrap();
        let claim = store.record_claim("r1", 3, 12, "done").unwrap();
        assert_eq!(store.open_claim("r1").unwrap().unwrap().summary, "done");
        store.settle_claim(claim, "rejected").unwrap();
        assert!(store.open_claim("r1").unwrap().is_none());

        store
            .add_checkpoint("r1", None, 2, &json!({"tree": "a"}), None)
            .unwrap();
        store
            .add_checkpoint("r1", Some(1), 30, &json!({"tree": "b"}), Some("abc123"))
            .unwrap();
        let checkpoints = store.checkpoints("r1").unwrap();
        assert_eq!(checkpoints.len(), 2);
        assert_eq!(checkpoints[1].task, Some(1));
        assert_eq!(checkpoints[1].git_commit.as_deref(), Some("abc123"));
        // Many more: only the newest are kept, and the last one with a commit stays.
        for seq in 0..50 {
            store
                .add_checkpoint("r1", None, 100 + seq, &json!({}), None)
                .unwrap();
        }
        let kept = store.checkpoints("r1").unwrap();
        assert_eq!(kept.len(), CHECKPOINTS_KEPT + 1);
        assert_eq!(kept[0].git_commit.as_deref(), Some("abc123"));
        assert_eq!(kept.last().unwrap().event_seq, 149);
        assert_eq!(checkpoints[0].snapshot["tree"], "a");
    }

    #[test]
    fn deleting_runs_removes_their_rows_and_leaves_other_runs_alone() {
        let mut store = TaskStore::in_memory().unwrap();
        for id in ["r1", "r2", "r3"] {
            store
                .create_run(
                    id,
                    &contract(),
                    Path::new("/work"),
                    "demo",
                    "fake",
                    &json!({}),
                )
                .unwrap();
            store.record_claim(id, 1, 2, "done").unwrap();
            store
                .add_checkpoint(id, None, 3, &json!({"tree": id}), None)
                .unwrap();
        }
        let mut ids = store.run_ids().unwrap();
        ids.sort();
        assert_eq!(ids, ["r1", "r2", "r3"]);
        assert!(store.delete_run("r1").unwrap());
        assert!(!store.delete_run("missing").unwrap());
        assert!(store.run("r1").unwrap().is_none());
        assert!(store.tasks("r1").unwrap().is_empty());
        assert!(store.open_claim("r1").unwrap().is_none());
        assert!(store.checkpoints("r1").unwrap().is_empty());
        assert!(store.run("r2").unwrap().is_some());
        assert_eq!(store.tasks("r2").unwrap().len(), contract().criteria.len());
        assert!(store.open_claim("r2").unwrap().is_some());
        assert_eq!(store.checkpoints("r2").unwrap().len(), 1);
        let removed = store
            .delete_runs(&["r2".into(), "r3".into(), "r3".into()])
            .unwrap();
        assert_eq!(removed, 2);
        assert!(store.run_ids().unwrap().is_empty());
    }
}
