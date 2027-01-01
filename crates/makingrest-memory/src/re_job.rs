//! Durable jobs: compositions of analysis steps that go on after an interruption.
//!
//! A job keeps its whole request and one row for each call that was made: a step, or one
//! item of a step that runs for several. Each row is written as soon as its call is done,
//! with a checksum, so a fresh process finds exactly what succeeded. What a row holds is up
//! to the toolpack; large outputs are files it names by their `rs_` handle.
//!
//! `resume_count` is also the turn of the process that runs the job. Every write names it,
//! so a process whose job was taken over cannot write into the other one's progress.

use crate::re_evidence::immediate;
use crate::sqlite::backend;
use crate::{MemoryError, SqliteStore};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::fmt;

pub(crate) const JOB_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS re_jobs (
  job_id TEXT PRIMARY KEY,
  version INTEGER NOT NULL,
  request_hash TEXT NOT NULL,
  request TEXT NOT NULL,
  workdir TEXT NOT NULL,
  case_id TEXT,
  run_id TEXT,
  status TEXT NOT NULL,
  steps INTEGER NOT NULL,
  steps_ok INTEGER NOT NULL DEFAULT 0,
  calls_ok INTEGER NOT NULL DEFAULT 0,
  calls_failed INTEGER NOT NULL DEFAULT 0,
  next_step INTEGER NOT NULL DEFAULT 0,
  next_item INTEGER NOT NULL DEFAULT 0,
  units INTEGER NOT NULL DEFAULT 0,
  record_handle TEXT,
  error TEXT,
  resume_count INTEGER NOT NULL DEFAULT 0,
  heartbeat_at INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS re_jobs_case ON re_jobs(case_id);
CREATE TABLE IF NOT EXISTS re_job_units (
  job_id TEXT NOT NULL,
  step INTEGER NOT NULL,
  item INTEGER NOT NULL,
  state TEXT NOT NULL,
  checksum TEXT NOT NULL,
  PRIMARY KEY (job_id, step, item)
);
";

/// The form of the rows. A job written in another form is refused.
const VERSION: i64 = 1;
/// A running job whose heartbeat is older than this was left by a process that is gone.
pub const RE_JOB_STALE_MS: i64 = 30_000;
/// The `item` of the row about a step as a whole.
const WHOLE_STEP: i64 = -1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReJobStatus {
    Running,
    Completed,
    /// Every step ran, and some items of a step failed.
    Partial,
    Failed,
    Cancelled,
}

text_enum!(ReJobStatus {
    Running => "running",
    Completed => "completed",
    Partial => "partial",
    Failed => "failed",
    Cancelled => "cancelled",
});

/// How far a job got.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReJobProgress {
    pub steps_ok: usize,
    /// Single calls, counting each item of a step.
    pub calls_ok: usize,
    pub calls_failed: usize,
    /// Where it goes on, both counted from 0.
    pub next_step: usize,
    pub next_item: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReJob {
    pub job_id: String,
    /// SHA-256 of `request`.
    pub request_hash: String,
    /// The canonical JSON of the whole request.
    pub request: String,
    /// What relative paths in the request start from.
    pub workdir: String,
    pub case_id: Option<String>,
    pub run_id: Option<String>,
    pub status: ReJobStatus,
    pub steps: usize,
    pub progress: ReJobProgress,
    /// How many unit rows it has.
    units: usize,
    /// The execution record of the last time it stopped.
    pub record_handle: Option<String>,
    pub error: Option<String>,
    pub resume_count: u64,
    pub heartbeat_at: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct NewReJob<'a> {
    pub request: &'a str,
    pub workdir: &'a str,
    pub steps: usize,
    pub case_id: Option<&'a str>,
    pub run_id: Option<&'a str>,
}

/// The saved state of a step, or of one item of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReJobUnit {
    pub step: usize,
    /// `None` for the step as a whole.
    pub item: Option<usize>,
    pub state: String,
}

#[derive(Debug)]
pub enum ReJobError {
    Unknown(String),
    /// Another process is running it.
    Busy {
        job_id: String,
        age_ms: i64,
    },
    /// Another process took it over, or ended it.
    Lost(String),
    /// What is stored does not add up, so nothing is taken from it.
    Corrupt {
        job_id: String,
        why: String,
    },
    Store(MemoryError),
}

impl fmt::Display for ReJobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(id) => write!(f, "unknown job `{id}`"),
            Self::Busy { job_id, age_ms } => write!(
                f,
                "busy job: {job_id} is running elsewhere, last heard of {} s ago",
                age_ms / 1000
            ),
            Self::Lost(id) => write!(f, "busy job: {id} was taken over by another collect"),
            Self::Corrupt { job_id, why } => {
                write!(f, "corrupt job checkpoint: {job_id}: {why}")
            }
            Self::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ReJobError {}

impl From<MemoryError> for ReJobError {
    fn from(e: MemoryError) -> Self {
        Self::Store(e)
    }
}

fn store_error(e: rusqlite::Error) -> ReJobError {
    ReJobError::Store(backend(e))
}

fn corrupt(job_id: &str, why: impl Into<String>) -> ReJobError {
    ReJobError::Corrupt {
        job_id: job_id.to_string(),
        why: why.into(),
    }
}

fn sha256(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Covers the place as well, so a row that was moved does not pass either.
fn checksum(job_id: &str, step: i64, item: i64, state: &str) -> String {
    sha256(&format!("{job_id}/{step}/{item}/{state}"))
}

impl ReJob {
    /// One line on an unfinished job, for the case it belongs to.
    pub(crate) fn line(&self) -> String {
        format!(
            "job {} {}, {} of {} steps done (re_analysis_collect)",
            self.job_id, self.status, self.progress.steps_ok, self.steps
        )
    }
}

const JOB_COLUMNS: &str = "job_id, version, request_hash, request, workdir, case_id, run_id, \
     status, steps, steps_ok, calls_ok, calls_failed, next_step, next_item, units, \
     record_handle, error, resume_count, heartbeat_at, created_at, updated_at";

/// Reads a job, with its version and status text still to be checked.
fn job_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(ReJob, i64, String)> {
    let count = |i: usize| Ok::<_, rusqlite::Error>(row.get::<_, i64>(i)?.max(0) as usize);
    let status: String = row.get(7)?;
    let job = ReJob {
        job_id: row.get(0)?,
        request_hash: row.get(2)?,
        request: row.get(3)?,
        workdir: row.get(4)?,
        case_id: row.get(5)?,
        run_id: row.get(6)?,
        status: ReJobStatus::parse(&status).unwrap_or(ReJobStatus::Failed),
        steps: count(8)?,
        progress: ReJobProgress {
            steps_ok: count(9)?,
            calls_ok: count(10)?,
            calls_failed: count(11)?,
            next_step: count(12)?,
            next_item: count(13)?,
        },
        units: count(14)?,
        record_handle: row.get(15)?,
        error: row.get(16)?,
        resume_count: count(17)? as u64,
        heartbeat_at: row.get(18)?,
        created_at: row.get(19)?,
        updated_at: row.get(20)?,
    };
    Ok((job, row.get(1)?, status))
}

fn find_job(conn: &Connection, job_id: &str) -> Result<ReJob, ReJobError> {
    let (job, version, status) = conn
        .query_row(
            &format!("SELECT {JOB_COLUMNS} FROM re_jobs WHERE job_id = ?1"),
            params![job_id],
            job_from_row,
        )
        .optional()
        .map_err(store_error)?
        .ok_or_else(|| ReJobError::Unknown(job_id.chars().take(64).collect()))?;
    if version != VERSION {
        return Err(corrupt(
            job_id,
            format!("it has format {version}, and this version reads {VERSION}"),
        ));
    }
    if ReJobStatus::parse(&status).is_none() {
        return Err(corrupt(job_id, "its status is unknown"));
    }
    if sha256(&job.request) != job.request_hash {
        return Err(corrupt(job_id, "its request does not match its hash"));
    }
    Ok(job)
}

fn write_progress(
    conn: &Connection,
    job_id: &str,
    turn: u64,
    progress: &ReJobProgress,
    now: i64,
) -> Result<(), ReJobError> {
    let changed = conn
        .execute(
            "UPDATE re_jobs SET steps_ok = ?3, calls_ok = ?4, calls_failed = ?5, next_step = ?6,
               next_item = ?7, heartbeat_at = ?8, updated_at = ?8,
               units = (SELECT COUNT(*) FROM re_job_units u WHERE u.job_id = ?1)
             WHERE job_id = ?1 AND resume_count = ?2 AND status = 'running'",
            params![
                job_id,
                turn as i64,
                progress.steps_ok as i64,
                progress.calls_ok as i64,
                progress.calls_failed as i64,
                progress.next_step as i64,
                progress.next_item as i64,
                now
            ],
        )
        .map_err(store_error)?;
    if changed == 0 {
        return Err(ReJobError::Lost(job_id.to_string()));
    }
    Ok(())
}

impl SqliteStore {
    /// Opens a job, which is then running.
    pub fn re_create_job(&self, new: &NewReJob<'_>) -> Result<ReJob, ReJobError> {
        self.conn
            .query_row(
                &format!(
                    "INSERT INTO re_jobs (job_id, version, request_hash, request, workdir,
                       case_id, run_id, status, steps, heartbeat_at, created_at, updated_at)
                     VALUES ('job_' || lower(hex(randomblob(8))), ?1, ?2, ?3, ?4, ?5, ?6,
                       'running', ?7, ?8, ?8, ?8)
                     RETURNING {JOB_COLUMNS}"
                ),
                params![
                    VERSION,
                    sha256(new.request),
                    new.request,
                    new.workdir,
                    new.case_id,
                    new.run_id,
                    new.steps as i64,
                    self.clock.now_ms()
                ],
                job_from_row,
            )
            .map(|(job, ..)| job)
            .map_err(store_error)
    }

    /// A job, once its request still has its hash.
    pub fn re_job(&self, job_id: &str) -> Result<ReJob, ReJobError> {
        find_job(&self.conn, job_id)
    }

    /// Fails while another process is running the job.
    pub fn re_check_job_idle(&self, job: &ReJob) -> Result<(), ReJobError> {
        let age_ms = self.clock.now_ms() - job.heartbeat_at;
        if job.status == ReJobStatus::Running && age_ms < RE_JOB_STALE_MS {
            return Err(ReJobError::Busy {
                job_id: job.job_id.clone(),
                age_ms: age_ms.max(0),
            });
        }
        Ok(())
    }

    /// Every saved unit of a job in order, each step before its items. Fails when one was
    /// changed or is missing.
    pub fn re_job_units(&self, job: &ReJob) -> Result<Vec<ReJobUnit>, ReJobError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT step, item, state, checksum FROM re_job_units
                 WHERE job_id = ?1 ORDER BY step, item",
            )
            .map_err(store_error)?;
        let rows = stmt
            .query_map(params![job.job_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(store_error)?;
        let mut units = Vec::new();
        for row in rows {
            let (step, item, state, sum) = row.map_err(store_error)?;
            if sum != checksum(&job.job_id, step, item, &state) {
                return Err(corrupt(
                    &job.job_id,
                    format!("step {step} does not match its checksum"),
                ));
            }
            units.push(ReJobUnit {
                step: step as usize,
                item: (item != WHOLE_STEP).then_some(item as usize),
                state,
            });
        }
        if units.len() != job.units {
            return Err(corrupt(
                &job.job_id,
                format!("it has {} saved calls, not {}", units.len(), job.units),
            ));
        }
        Ok(units)
    }

    /// Takes a job up again as it was read into `job`, and drops what is saved from step
    /// `keep_steps` on. Fails when another process took it up first.
    pub fn re_resume_job(
        &self,
        job: &ReJob,
        keep_steps: usize,
        run_id: Option<&str>,
    ) -> Result<ReJob, ReJobError> {
        let now = self.clock.now_ms();
        let tx = immediate(&self.conn)?;
        let current = find_job(&tx, &job.job_id)?;
        if current.resume_count != job.resume_count {
            return Err(ReJobError::Lost(current.job_id));
        }
        self.re_check_job_idle(&current)?;
        tx.execute(
            "DELETE FROM re_job_units WHERE job_id = ?1 AND step >= ?2",
            params![job.job_id, keep_steps as i64],
        )
        .map_err(store_error)?;
        tx.execute(
            "UPDATE re_jobs SET status = 'running', error = NULL, resume_count = resume_count + 1,
               run_id = COALESCE(?2, run_id), heartbeat_at = ?3, updated_at = ?3,
               units = (SELECT COUNT(*) FROM re_job_units u WHERE u.job_id = ?1)
             WHERE job_id = ?1",
            params![job.job_id, run_id, now],
        )
        .map_err(store_error)?;
        let taken = find_job(&tx, &job.job_id)?;
        tx.commit().map_err(store_error)?;
        Ok(taken)
    }

    /// Saves units and how far the job got, all or nothing. `turn` is the `resume_count`
    /// the job was taken up with.
    pub fn re_checkpoint_job(
        &self,
        job_id: &str,
        turn: u64,
        units: &[ReJobUnit],
        progress: &ReJobProgress,
    ) -> Result<(), ReJobError> {
        let tx = immediate(&self.conn)?;
        for unit in units {
            let (step, item) = (unit.step as i64, unit.item.map_or(WHOLE_STEP, |i| i as i64));
            tx.execute(
                "INSERT OR REPLACE INTO re_job_units (job_id, step, item, state, checksum)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    job_id,
                    step,
                    item,
                    unit.state,
                    checksum(job_id, step, item, &unit.state)
                ],
            )
            .map_err(store_error)?;
        }
        write_progress(&tx, job_id, turn, progress, self.clock.now_ms())?;
        tx.commit().map_err(store_error)
    }

    /// Says that the job is still being worked on.
    pub fn re_beat_job(&self, job_id: &str, turn: u64) -> Result<(), ReJobError> {
        let changed = self
            .conn
            .execute(
                "UPDATE re_jobs SET heartbeat_at = ?3
                 WHERE job_id = ?1 AND resume_count = ?2 AND status = 'running'",
                params![job_id, turn as i64, self.clock.now_ms()],
            )
            .map_err(store_error)?;
        if changed == 0 {
            return Err(ReJobError::Lost(job_id.to_string()));
        }
        Ok(())
    }

    /// Ends the turn. What was saved stays, and the job can be resumed unless it completed.
    pub fn re_end_job(
        &self,
        job_id: &str,
        turn: u64,
        status: ReJobStatus,
        progress: &ReJobProgress,
        record_handle: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), ReJobError> {
        let tx = immediate(&self.conn)?;
        write_progress(&tx, job_id, turn, progress, self.clock.now_ms())?;
        tx.execute(
            "UPDATE re_jobs SET status = ?2, record_handle = COALESCE(?3, record_handle),
               error = ?4 WHERE job_id = ?1",
            params![job_id, status.as_str(), record_handle, error],
        )
        .map_err(store_error)?;
        tx.commit().map_err(store_error)
    }

    /// The latest job of a case, unless it ran to its end.
    pub fn re_unfinished_job(&self, case_id: &str) -> Result<Option<ReJob>, MemoryError> {
        let job = self
            .conn
            .query_row(
                &format!(
                    "SELECT {JOB_COLUMNS} FROM re_jobs WHERE case_id = ?1
                     ORDER BY rowid DESC LIMIT 1"
                ),
                params![case_id],
                job_from_row,
            )
            .optional()
            .map_err(backend)?;
        Ok(job
            .map(|(job, ..)| job)
            .filter(|job| !matches!(job.status, ReJobStatus::Completed | ReJobStatus::Partial)))
    }
}
