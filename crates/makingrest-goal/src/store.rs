//! The task store: one SQLite file with every run's goal contract, task list, saved state,
//! claims, and checkpoints. The event log says what happened. This store says where a run
//! stands, so `makingrest resume` can pick it up after a kill.

use crate::{GoalContract, Verifier};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::fmt;
use std::path::{Path, PathBuf};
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
  updated_at INTEGER NOT NULL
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
    /// Every check passed.
    Verified,
    /// The model finished a run that had no checks.
    Finished,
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
            "stopped" => RunStatus::Stopped,
            "stuck" => RunStatus::Stuck,
            "failed" => RunStatus::Failed,
            _ => return None,
        })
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
    /// `accepted`, `rejected`, or None while the checks have not finished.
    pub result: Option<String>,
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
    let removed = tx
        .execute("DELETE FROM runs WHERE run_id = ?1", params![run_id])
        .map_err(db)?;
    Ok(removed > 0)
}

pub struct TaskStore {
    conn: Connection,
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
        let conn = Connection::open(path).map_err(db)?;
        // Write-ahead logging lets an executor in another process write while this one
        // reads and writes. It sticks to the file, so this only does work the first time.
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(db)?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self, StoreError> {
        Self::init(Connection::open_in_memory().map_err(db)?)
    }

    fn init(conn: Connection) -> Result<Self, StoreError> {
        conn.busy_timeout(Duration::from_secs(5)).map_err(db)?;
        conn.execute_batch(SCHEMA).map_err(db)?;
        Ok(Self { conn })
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
        let now = now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        tx.execute(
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
            tx.execute(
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
        tx.commit().map_err(db)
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
                "SELECT contract, workdir, project, model, settings, status, detail, state, created_at, updated_at FROM runs WHERE run_id = ?1",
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
        )) = row
        else {
            return Ok(None);
        };
        Ok(Some(RunRecord {
            run_id: run_id.to_string(),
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
