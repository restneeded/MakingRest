//! Durable jobs: checkpoints, turns, heartbeats, and damaged rows.

use makingrest_memory::{
    ManualClock, NewReJob, RE_JOB_STALE_MS, ReJob, ReJobError, ReJobProgress, ReJobStatus,
    ReJobUnit, SqliteStore,
};
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::Arc;

const GAME: &str = "a3f1c0de00000000000000000000000000000000000000000000000000000001";

struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
    clock: ManualClock,
    store: SqliteStore,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let clock = ManualClock::new(1_000_000);
    let store = SqliteStore::open(&path)
        .unwrap()
        .with_clock(Arc::new(clock.clone()));
    Fixture {
        _dir: dir,
        path,
        clock,
        store,
    }
}

impl Fixture {
    fn reopened(&self) -> SqliteStore {
        let store = SqliteStore::open(&self.path).unwrap();
        store.with_clock(Arc::new(self.clock.clone()))
    }

    fn create(&self, case_id: Option<&str>) -> ReJob {
        let new = NewReJob {
            request: r#"{"steps":[]}"#,
            workdir: "C:\\work",
            steps: 3,
            case_id,
            run_id: Some("run-1"),
        };
        self.store.re_create_job(&new).unwrap()
    }

    fn sql(&self, text: &str) {
        let changed = Connection::open(&self.path)
            .unwrap()
            .execute(text, [])
            .unwrap();
        assert!(changed > 0, "{text}");
    }
}

fn unit(step: usize, item: Option<usize>, state: &str) -> ReJobUnit {
    ReJobUnit {
        step,
        item,
        state: state.into(),
    }
}

fn at(steps_ok: usize, next_item: usize) -> ReJobProgress {
    ReJobProgress {
        steps_ok,
        calls_ok: steps_ok + next_item,
        calls_failed: 0,
        next_step: steps_ok,
        next_item,
    }
}

#[test]
fn a_reopened_store_has_every_checkpoint() {
    let f = fixture();
    let job = f.create(None);
    assert!(job.job_id.starts_with("job_"));
    assert_eq!(job.request_hash.len(), 64);
    assert_eq!((job.status, job.resume_count), (ReJobStatus::Running, 0));
    let id = &job.job_id;
    f.clock.advance(5);
    let first = [unit(0, None, "a")];
    f.store.re_checkpoint_job(id, 0, &first, &at(1, 0)).unwrap();
    let second = [unit(1, None, "fan"), unit(1, Some(0), "b")];
    f.store
        .re_checkpoint_job(id, 0, &second, &at(1, 1))
        .unwrap();
    // A unit saved again takes the place of what was there.
    let third = [unit(1, Some(1), "c"), unit(0, None, "a2")];
    f.store.re_checkpoint_job(id, 0, &third, &at(1, 2)).unwrap();

    let store = f.reopened();
    let job = store.re_job(id).unwrap();
    assert_eq!(job.progress, at(1, 2));
    assert_eq!(job.heartbeat_at, 1_000_005);
    assert_eq!(
        store.re_job_units(&job).unwrap(),
        [
            unit(0, None, "a2"),
            unit(1, None, "fan"),
            unit(1, Some(0), "b"),
            unit(1, Some(1), "c"),
        ]
    );
}

#[test]
fn only_one_process_runs_a_job() {
    let f = fixture();
    let job = f.create(None);
    let id = &job.job_id;
    f.store
        .re_checkpoint_job(id, 0, &[unit(0, None, "a"), unit(1, None, "b")], &at(2, 0))
        .unwrap();
    let other = f.reopened();
    let seen = other.re_job(id).unwrap();
    assert!(matches!(
        other.re_resume_job(&seen, 2, None),
        Err(ReJobError::Busy { .. })
    ));
    // A heartbeat keeps it, and without one it can be taken over.
    f.clock.advance(RE_JOB_STALE_MS - 1);
    f.store.re_beat_job(id, 0).unwrap();
    f.clock.advance(RE_JOB_STALE_MS - 1);
    let seen = other.re_job(id).unwrap();
    assert!(other.re_check_job_idle(&seen).is_err());
    f.clock.advance(1);
    let taken = other.re_resume_job(&seen, 1, Some("run-2")).unwrap();
    assert_eq!(taken.resume_count, 1);
    assert_eq!(taken.run_id.as_deref(), Some("run-2"));
    assert_eq!(other.re_job_units(&taken).unwrap(), [unit(0, None, "a")]);

    // The first process can write nothing more, not even part of a checkpoint.
    let lost = |result: Result<(), ReJobError>| {
        assert!(matches!(result, Err(ReJobError::Lost(_))), "{result:?}");
    };
    lost(f.store.re_beat_job(id, 0));
    lost(
        f.store
            .re_checkpoint_job(id, 0, &[unit(0, None, "late")], &at(1, 0)),
    );
    lost(
        f.store
            .re_end_job(id, 0, ReJobStatus::Failed, &at(1, 0), None, None),
    );
    assert!(matches!(
        f.store.re_resume_job(&seen, 1, None),
        Err(ReJobError::Lost(_))
    ));
    assert_eq!(other.re_job_units(&taken).unwrap(), [unit(0, None, "a")]);

    let record = Some("rs_0123456789ab");
    other
        .re_end_job(id, 1, ReJobStatus::Cancelled, &at(1, 0), record, Some("x"))
        .unwrap();
    let ended = other.re_job(id).unwrap();
    assert_eq!(ended.record_handle.as_deref(), record);
    assert_eq!(ended.error.as_deref(), Some("x"));
    // An ended job can be taken up at once.
    let again = f.store.re_resume_job(&ended, 1, None).unwrap();
    assert_eq!((again.resume_count, again.error), (2, None));
}

#[test]
fn damaged_rows_are_refused() {
    let corrupt = |change: &str| {
        let f = fixture();
        let id = f.create(None).job_id;
        let units = [unit(0, None, "a"), unit(1, None, "b")];
        f.store
            .re_checkpoint_job(&id, 0, &units, &at(2, 0))
            .unwrap();
        f.sql(change);
        let read = f.store.re_job(&id).and_then(|j| f.store.re_job_units(&j));
        assert!(
            matches!(read, Err(ReJobError::Corrupt { .. })),
            "{change}: {read:?}"
        );
    };
    corrupt("UPDATE re_job_units SET state = 'x' WHERE step = 1");
    corrupt("UPDATE re_job_units SET step = 5 WHERE step = 1");
    corrupt("DELETE FROM re_job_units WHERE step = 1");
    corrupt("UPDATE re_jobs SET request = '{}'");
    corrupt("UPDATE re_jobs SET status = 'odd'");
    corrupt("UPDATE re_jobs SET version = 99");

    let f = fixture();
    assert!(matches!(
        f.store.re_job("job_x"),
        Err(ReJobError::Unknown(_))
    ));
}

#[test]
fn a_case_shows_its_unfinished_job() {
    let f = fixture();
    let case = f
        .store
        .re_create_case(GAME, "title", Some("run-1"))
        .unwrap();
    let digest = || {
        let lines = f.store.re_digest_lines("run-1", None, 24).unwrap();
        lines.join("\n")
    };
    assert!(!digest().contains("job_"));
    let job = f.create(Some(&case.case_id));
    let id = &job.job_id;
    f.store
        .re_checkpoint_job(id, 0, &[unit(0, None, "a")], &at(1, 0))
        .unwrap();
    f.store
        .re_end_job(id, 0, ReJobStatus::Failed, &at(1, 0), None, None)
        .unwrap();
    let text = digest();
    assert!(
        text.contains(&format!("job {id} failed, 1 of 3 steps done")),
        "{text}"
    );
    let job = f.store.re_job(id).unwrap();
    let job = f.store.re_resume_job(&job, 1, None).unwrap();
    f.store
        .re_end_job(
            id,
            job.resume_count,
            ReJobStatus::Completed,
            &at(3, 0),
            None,
            None,
        )
        .unwrap();
    assert!(!digest().contains("job_"));
    assert_eq!(f.store.re_case(&case.case_id).unwrap(), case);
}
