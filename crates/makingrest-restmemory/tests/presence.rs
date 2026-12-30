//! The active runs in memory and in PostgreSQL. Every scenario runs on both, and `open` makes a
//! new backend for the same store, as another process would have. See `database/mod.rs` for how
//! to name a server.

#[macro_use]
mod database;

use database::Database;
use makingrest_restmemory::PresenceRefusal::*;
use makingrest_restmemory::*;
use std::sync::Barrier;
use std::thread::scope;

trait Backend: PresenceBackend + InstallationBackend + Send + Sync {}
impl<B: PresenceBackend + InstallationBackend + Send + Sync> Backend for B {}

macro_rules! on_both {
    ($($scenario:ident,)+) => {
        mod memory {
            use super::*;
            $(#[test]
            fn $scenario() {
                let store = MemoryStore::default();
                super::$scenario(|| MemoryBackend::open(&store));
            })+
        }
        mod postgres_server {
            use super::*;
            $(#[test]
            fn $scenario() {
                if let Some(database) = Database::migrated(stringify!($scenario)) {
                    super::$scenario(|| database.backend());
                }
            })+
        }
    };
}

on_both! {
    presence_survives_reopening,
    presence_needs_an_installation_that_is_not_revoked,
    a_run_is_active_for_ninety_seconds_after_each_heartbeat,
    a_heartbeat_makes_an_ended_run_active_again,
    a_resumed_run_is_kept_for_a_day_after_its_last_end,
    the_last_run_heard_from_is_the_current_one,
    an_installation_only_changes_its_own_run,
    active_runs_are_listed_last_heard_from_first,
    simultaneous_runs_leave_one_current,
    simultaneous_heartbeats_after_a_day_all_succeed,
    stale_presence_is_deleted_after_a_day,
    ended_presence_is_deleted_a_day_after_the_end,
}

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;
const A: [u8; 32] = [0xaa; 32];
const B: [u8; 32] = [0xbb; 32];

fn enrol(backend: impl InstallationBackend) -> Uuid {
    let limits = Limits {
        per_minute: 1,
        per_day: 1,
    };
    let registry = InstallationRegistry::new(backend, limits, TokenHashKey::from_bytes(&[7; 32]));
    registry.enrol().unwrap().installation_id
}

/// The outcome, where a failure of the storage is a failure of the test.
#[track_caller]
fn outcome<T>(result: Result<T, PresenceError>) -> Result<T, PresenceRefusal> {
    result.map_err(|error| match error {
        PresenceError::Refused(refusal) => refusal,
        error => panic!("{error:?}"),
    })
}

fn run(installation_id: Uuid, run_hash: [u8; 32], last_seen: i64) -> RunPresence {
    RunPresence {
        installation_id,
        run_hash,
        last_seen,
    }
}

fn presence_survives_reopening<B: Backend>(open: impl Fn() -> B) {
    let runs = || ActiveRuns::new(open());
    let one = enrol(open());
    assert_eq!(runs().active(NOW).unwrap(), []);
    runs().heartbeat(one, A, NOW).unwrap();
    assert_eq!(runs().active(NOW).unwrap(), [run(one, A, NOW)]);
    runs().end(one, A, NOW + 1).unwrap();
    assert_eq!(runs().active(NOW + 1).unwrap(), []);
    // That it ended is remembered too, and so is that it was resumed.
    assert_eq!(outcome(runs().end(one, A, NOW + 1)), Ok(()));
    runs().heartbeat(one, A, NOW + 2).unwrap();
    assert_eq!(runs().active(NOW + 2).unwrap(), [run(one, A, NOW + 2)]);
}

fn presence_needs_an_installation_that_is_not_revoked<B: Backend>(open: impl Fn() -> B) {
    let runs = ActiveRuns::new(open());
    let one = enrol(open());
    runs.heartbeat(one, A, NOW).unwrap();
    assert!(open().revoke(one).unwrap());
    // It could not answer a request for diagnostics, so it is not offered.
    assert_eq!(runs.active(NOW).unwrap(), []);
    for id in [one, Uuid::nil()] {
        let result = outcome(runs.heartbeat(id, A, NOW));
        assert_eq!(result, Err(InstallationNotFound));
    }
}

fn a_run_is_active_for_ninety_seconds_after_each_heartbeat<B: Backend>(open: impl Fn() -> B) {
    let runs = ActiveRuns::new(open());
    let one = enrol(open());
    runs.heartbeat(one, A, NOW).unwrap();
    runs.heartbeat(one, A, NOW + 60).unwrap();
    let last = run(one, A, NOW + 60);
    assert_eq!(runs.active(NOW + 149).unwrap(), [last]);
    assert_eq!(runs.active(NOW + 150).unwrap(), []);
    // A run that was only quiet for a while is active again.
    runs.heartbeat(one, A, NOW + 500).unwrap();
    assert_eq!(runs.active(NOW + 500).unwrap(), [run(one, A, NOW + 500)]);
    // A stale run can still be ended.
    runs.end(one, A, NOW + 1000).unwrap();
    assert_eq!(runs.active(NOW + 1000).unwrap(), []);
    runs.heartbeat(one, A, NOW + 1001).unwrap();
    assert_eq!(runs.active(NOW + 1001).unwrap(), [run(one, A, NOW + 1001)]);
}

fn a_heartbeat_makes_an_ended_run_active_again<B: Backend>(open: impl Fn() -> B) {
    let runs = ActiveRuns::new(open());
    let one = enrol(open());
    assert_eq!(outcome(runs.end(one, A, NOW)), Err(RunNotCurrent));
    runs.heartbeat(one, A, NOW).unwrap();
    // The end can be repeated, for example when its response was lost.
    let end_twice = |hash, at| {
        for now in [at, at + 1] {
            assert_eq!(outcome(runs.end(one, hash, now)), Ok(()));
            assert_eq!(runs.active(now).unwrap(), []);
        }
    };
    end_twice(A, NOW + 1);
    // The run was stopped and is resumed, as often as one likes.
    for at in [NOW + 10, NOW + 20] {
        runs.heartbeat(one, A, at).unwrap();
        assert_eq!(runs.active(at + 89).unwrap(), [run(one, A, at)]);
        assert_eq!(runs.active(at + 90).unwrap(), []);
        end_twice(A, at + 1);
    }
    // Another run takes its place. Neither its end nor its return brings back the first.
    runs.heartbeat(one, B, NOW + 30).unwrap();
    assert_eq!(outcome(runs.end(one, A, NOW + 31)), Err(RunNotCurrent));
    assert_eq!(runs.active(NOW + 31).unwrap(), [run(one, B, NOW + 30)]);
    end_twice(B, NOW + 32);
    assert_eq!(outcome(runs.end(one, A, NOW + 34)), Err(RunNotCurrent));
    assert_eq!(runs.active(NOW + 34).unwrap(), []);
    runs.heartbeat(one, B, NOW + 35).unwrap();
    assert_eq!(runs.active(NOW + 35).unwrap(), [run(one, B, NOW + 35)]);
}

fn a_resumed_run_is_kept_for_a_day_after_its_last_end<B: Backend>(open: impl Fn() -> B) {
    let runs = ActiveRuns::new(open());
    let one = enrol(open());
    runs.heartbeat(one, A, NOW).unwrap();
    runs.end(one, A, NOW + 1).unwrap();
    runs.heartbeat(one, A, NOW + 2).unwrap();
    runs.end(one, A, NOW + 50).unwrap();
    assert_eq!(outcome(runs.end(one, A, NOW + DAY + 49)), Ok(()));
    let late = outcome(runs.end(one, A, NOW + DAY + 50));
    assert_eq!(late, Err(RunNotCurrent));
}

fn the_last_run_heard_from_is_the_current_one<B: Backend>(open: impl Fn() -> B) {
    let runs = ActiveRuns::new(open());
    let one = enrol(open());
    runs.heartbeat(one, A, NOW).unwrap();
    runs.heartbeat(one, B, NOW).unwrap();
    assert_eq!(runs.active(NOW).unwrap(), [run(one, B, NOW)]);
    // The end of the run that was replaced leaves the current one alone.
    assert_eq!(outcome(runs.end(one, A, NOW + 1)), Err(RunNotCurrent));
    assert_eq!(runs.active(NOW + 1).unwrap(), [run(one, B, NOW)]);
    // When the current one ends, the other shows up with its next heartbeat.
    runs.end(one, B, NOW + 2).unwrap();
    assert_eq!(runs.active(NOW + 2).unwrap(), []);
    runs.heartbeat(one, A, NOW + 3).unwrap();
    assert_eq!(runs.active(NOW + 3).unwrap(), [run(one, A, NOW + 3)]);
}

fn an_installation_only_changes_its_own_run<B: Backend>(open: impl Fn() -> B) {
    let runs = ActiveRuns::new(open());
    let (one, other) = (enrol(open()), enrol(open()));
    runs.heartbeat(one, A, NOW).unwrap();
    for id in [other, Uuid::nil()] {
        assert_eq!(outcome(runs.end(id, A, NOW)), Err(RunNotCurrent));
    }
    // The same hash is another run when it comes from another installation.
    runs.heartbeat(other, A, NOW + 1).unwrap();
    let expected = [run(other, A, NOW + 1), run(one, A, NOW)];
    assert_eq!(runs.active(NOW + 1).unwrap(), expected);
    runs.end(other, A, NOW + 2).unwrap();
    assert_eq!(runs.active(NOW + 2).unwrap(), [run(one, A, NOW)]);
    assert_eq!(outcome(runs.heartbeat(one, A, NOW + 3)), Ok(()));
}

fn active_runs_are_listed_last_heard_from_first<B: Backend>(open: impl Fn() -> B) {
    let runs = ActiveRuns::new(open());
    let mut ids: Vec<_> = (0..4).map(|_| enrol(open())).collect();
    ids.sort();
    for (id, at) in ids.iter().zip([NOW, NOW + 5, NOW, NOW + 9]).rev() {
        runs.heartbeat(*id, A, at).unwrap();
    }
    let active = runs.active(NOW + 9).unwrap();
    let listed: Vec<_> = active.iter().map(|run| run.installation_id).collect();
    assert_eq!(listed, [ids[3], ids[1], ids[0], ids[2]]);
}

/// Runs `call` with every number and backend at the same moment.
fn at_once<B: Sync, T: Send>(backends: &[B], call: impl Fn(usize, &B) -> T + Sync) -> Vec<T> {
    let barrier = Barrier::new(backends.len());
    let (barrier, call) = (&barrier, &call);
    scope(|scope| {
        let threads: Vec<_> = (0..)
            .zip(backends)
            .map(|(n, backend)| {
                scope.spawn(move || {
                    barrier.wait();
                    call(n, backend)
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    })
}

fn simultaneous_runs_leave_one_current<B: Backend>(open: impl Fn() -> B) {
    let runs = ActiveRuns::new(open());
    let backends: Vec<_> = (0..6).map(|_| open()).collect();
    for _ in 0..10 {
        let one = enrol(open());
        let started = at_once(&backends, |n, backend| {
            backend.heartbeat(&run(one, [n as u8; 32], NOW)).unwrap()
        });
        assert_eq!(started, [Ok(()); 6]);
        let mut active = runs.active(NOW).unwrap();
        active.retain(|run| run.installation_id == one);
        assert_eq!(active.len(), 1);
        // All of them end, and only the end of the current one counts.
        let ended = at_once(&backends, |n, backend| {
            backend.end_run(one, &[n as u8; 32], NOW).unwrap()
        });
        for (n, ended) in (0..).zip(ended) {
            let expected = match active[0].run_hash == [n; 32] {
                true => Ok(()),
                false => Err(RunNotCurrent),
            };
            assert_eq!(ended, expected);
        }
        assert_eq!(runs.active(NOW).unwrap(), []);
    }
}

/// Each call also deletes what the others are about to replace, which must not deadlock.
fn simultaneous_heartbeats_after_a_day_all_succeed<B: Backend>(open: impl Fn() -> B) {
    let runs = ActiveRuns::new(open());
    let backends: Vec<_> = (0..8).map(|_| open()).collect();
    let ids: Vec<_> = (0..4).map(|_| enrol(open())).collect();
    for day in 0..10 {
        let now = NOW + day * DAY;
        let results = at_once(&backends, |n, backend| {
            backend.heartbeat(&run(ids[n % 4], A, now)).unwrap()
        });
        assert_eq!(results, [Ok(()); 8]);
        assert_eq!(runs.active(now).unwrap().len(), 4);
    }
}

/// Every operation deletes what is too old, also of others and when it is refused.
fn check_deletion<B: Backend>(open: impl Fn() -> B, ended: bool) {
    type Operation<B> = fn(&ActiveRuns<B>, Uuid, i64);
    let operations: [Operation<B>; 5] = [
        |runs, other, now| assert!(runs.heartbeat(other, A, now).is_ok()),
        |runs, _, now| assert!(runs.heartbeat(Uuid::nil(), A, now).is_err()),
        |runs, other, now| assert!(runs.end(other, A, now).is_ok()),
        |runs, _, now| assert!(runs.end(Uuid::nil(), A, now).is_err()),
        |runs, _, now| assert!(runs.active(now).is_ok()),
    ];
    let runs = ActiveRuns::new(open());
    let other = enrol(open());
    // The day is counted from the end if there was one, and else from the last heartbeat.
    let end = NOW + DAY + if ended { 50 } else { 0 };
    for operation in operations {
        let one = enrol(open());
        runs.heartbeat(one, A, NOW).unwrap();
        if ended {
            runs.end(one, A, NOW + 50).unwrap();
            // A repeated end does not keep it any longer.
            runs.end(one, A, NOW + 60).unwrap();
        }
        runs.heartbeat(other, B, end - 1).unwrap();
        runs.heartbeat(other, A, end - 1).unwrap();
        operation(&runs, other, end - 1);
        assert_eq!(outcome(runs.end(one, A, NOW + 50)), Ok(()));
        if !ended {
            // That was an end, so there has to be a stale run again.
            runs.heartbeat(one, B, NOW).unwrap();
        }
        let hash = if ended { A } else { B };
        runs.heartbeat(other, B, end - 1).unwrap();
        runs.heartbeat(other, A, end - 1).unwrap();
        operation(&runs, other, end);
        // It was deleted and not just hidden, so it is also gone for an earlier time.
        let result = outcome(runs.end(one, hash, NOW + 50));
        assert_eq!(result, Err(RunNotCurrent));
    }
}

fn stale_presence_is_deleted_after_a_day<B: Backend>(open: impl Fn() -> B) {
    check_deletion(open, false);
}

fn ended_presence_is_deleted_a_day_after_the_end<B: Backend>(open: impl Fn() -> B) {
    check_deletion(open, true);
}

#[test]
fn the_names_of_refusals_are_stable() {
    let names = [InstallationNotFound, RunNotCurrent].map(PresenceRefusal::as_str);
    let expected = ["installation_not_found", "run_not_current"];
    assert_eq!(names, expected);
}

#[test]
fn the_table_has_no_place_for_anything_else() {
    let database = database!(migrated, "the_table_has_no_place_for_anything_else");
    let sql = "SELECT column_name::text FROM information_schema.columns \
               WHERE table_schema = current_schema() AND table_name = 'restmemory_presence' \
               ORDER BY 1";
    let rows = database.connect().query(sql, &[]).unwrap();
    let columns: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
    let expected = ["ended_at", "installation_id", "last_seen", "run_hash"];
    assert_eq!(columns, expected);
}

#[test]
fn the_rules_also_hold_for_sql() {
    let database = database!(migrated, "the_rules_also_hold_for_sql");
    let one = enrol(database.backend());
    let runs = ActiveRuns::new(database.backend());
    runs.heartbeat(one, A, NOW).unwrap();
    let mut client = database.connect();
    let mut code = |sql: &str| {
        let error = client.batch_execute(sql).unwrap_err();
        error.code().unwrap().code().to_string()
    };
    for size in [31, 33] {
        let hash = format!("convert_to(repeat('x', {size}), 'UTF8')");
        let sql = format!("UPDATE restmemory_presence SET run_hash = {hash}");
        assert_eq!(code(&sql), "23514");
    }
    let second = "INSERT INTO restmemory_presence \
                  SELECT installation_id, sha256('x'), last_seen FROM restmemory_presence";
    assert_eq!(code(second), "23505");
    let unknown = "INSERT INTO restmemory_presence \
                   VALUES ('00000000-0000-0000-0000-000000000000', sha256('x'), 1)";
    assert_eq!(code(unknown), "23503");
}

#[test]
fn a_heartbeat_that_waited_sees_the_end_and_the_revocation() {
    let database = database!(
        migrated,
        "a_heartbeat_that_waited_sees_the_end_and_the_revocation"
    );
    let one = enrol(database.backend());
    let runs = ActiveRuns::new(database.backend());
    runs.heartbeat(one, A, NOW).unwrap();
    let mut client = database.connect();
    for (change, expected) in [
        (
            "UPDATE restmemory_presence SET ended_at = last_seen",
            Ok(()),
        ),
        (
            "UPDATE restmemory_installations SET revoked = true",
            Err(InstallationNotFound),
        ),
    ] {
        let mut first = client.transaction().unwrap();
        first.batch_execute(change).unwrap();
        scope(|scope| {
            let waiting = scope.spawn(|| outcome(runs.heartbeat(one, A, NOW + 1)));
            database.wait_for_blocked(1);
            first.commit().unwrap();
            assert_eq!(waiting.join().unwrap(), expected);
        });
        // The heartbeat came after the end, so the run goes on.
        if expected.is_ok() {
            assert_eq!(runs.active(NOW + 1).unwrap(), [run(one, A, NOW + 1)]);
        }
    }
}

/// Another call that is deleting the same rows holds up no list, and they are not returned.
#[test]
fn deleting_does_not_wait() {
    let database = database!(migrated, "deleting_does_not_wait");
    let one = enrol(database.backend());
    let runs = ActiveRuns::new(database.backend());
    runs.heartbeat(one, A, NOW).unwrap();
    let mut client = database.connect();
    let mut deleting = client.transaction().unwrap();
    let sql = "DELETE FROM restmemory_presence";
    assert_eq!(deleting.execute(sql, &[]).unwrap(), 1);
    assert_eq!(runs.active(NOW + DAY).unwrap(), []);
    deleting.rollback().unwrap();
    assert_eq!(runs.active(NOW).unwrap(), [run(one, A, NOW)]);
}
