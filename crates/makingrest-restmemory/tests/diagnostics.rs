//! The diagnostics mailbox in memory and in PostgreSQL. Every scenario runs on both, and `open`
//! makes a new backend for the same store, as another process would have. See `database/mod.rs`
//! for how to name a server.

#[macro_use]
mod database;

use database::Database;
use makingrest_restmemory::DiagnosticsRefusal::*;
use makingrest_restmemory::*;
use ring::digest::{SHA256, digest};
use std::collections::HashSet;
use std::sync::Barrier;
use std::thread::scope;

trait Backend: DiagnosticsBackend + InstallationBackend + Send + Sync {}
impl<B: DiagnosticsBackend + InstallationBackend + Send + Sync> Backend for B {}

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
    requests_and_bundles_survive_reopening,
    a_request_needs_an_installation_that_can_answer,
    the_time_to_answer_is_limited,
    a_request_is_answered_once,
    only_the_owner_sees_and_answers_a_request,
    a_bundle_needs_a_valid_size_and_hash,
    one_of_simultaneous_answers_is_stored,
    bundles_are_deleted_after_seven_days,
    unanswered_requests_are_deleted_seven_days_after_they_expired,
    nothing_that_can_be_logged_has_the_bundle,
}

const NOW: i64 = 1_800_000_000;
const TTL: u32 = MAX_DIAGNOSTICS_TTL;
const WEEK: i64 = 7 * 86_400;

fn enrol(backend: impl InstallationBackend) -> Uuid {
    let limits = Limits {
        per_minute: 1,
        per_day: 1,
    };
    let registry = InstallationRegistry::new(backend, limits, TokenHashKey::from_bytes(&[7; 32]));
    registry.enrol().unwrap().installation_id
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    digest(&SHA256, bytes).as_ref().try_into().unwrap()
}

/// The outcome, where a failure of the storage is a failure of the test.
#[track_caller]
fn outcome<T>(result: Result<T, DiagnosticsError>) -> Result<T, DiagnosticsRefusal> {
    result.map_err(|error| match error {
        DiagnosticsError::Refused(refusal) => refusal,
        error => panic!("{error:?}"),
    })
}

/// Answers with a bundle that is valid.
#[track_caller]
fn respond(
    backend: impl DiagnosticsBackend,
    installation: Uuid,
    request: Uuid,
    bytes: &[u8],
    now: i64,
) -> Result<(), DiagnosticsRefusal> {
    let mailbox = DiagnosticsMailbox::new(backend);
    outcome(mailbox.respond(installation, request, bytes.to_vec(), sha256(bytes), now))
}

fn requests_and_bundles_survive_reopening<B: Backend>(open: impl Fn() -> B) {
    let mailbox = || DiagnosticsMailbox::new(open());
    let one = enrol(open());
    let first = mailbox().create(one, Some([9; 32]), TTL, NOW).unwrap();
    let second = mailbox().create(one, None, 60, NOW + 1).unwrap();
    let expected = DiagnosticsRequest {
        request_id: first.request_id,
        installation_id: one,
        run_hash: Some([9; 32]),
        created_at: NOW,
        expires_at: NOW + 900,
    };
    assert_eq!(first, expected);
    assert_eq!((second.run_hash, second.expires_at), (None, NOW + 61));
    let ids = HashSet::from([first.request_id, second.request_id]);
    assert_eq!(ids.len(), 2);
    assert!(ids.iter().all(|id| id.get_version_num() == 4));

    let pending = |now| mailbox().pending(one, now).unwrap();
    assert_eq!(pending(NOW + 1), [first.clone(), second.clone()]);
    // Any bytes will do, because nothing looks into them.
    let bytes: Vec<u8> = (0..=255).cycle().take(MAX_DIAGNOSTICS_BYTES).collect();
    let result = respond(open(), one, first.request_id, &bytes, NOW + 2);
    assert_eq!(result, Ok(()));
    assert_eq!(pending(NOW + 2), [second]);
    for _ in 0..2 {
        let response = mailbox().fetch(first.request_id, NOW + 3).unwrap();
        assert_eq!(response.request, first);
        assert_eq!(response.responded_at, NOW + 2);
        assert_eq!(response.bundle.bytes(), bytes);
        assert_eq!(response.bundle.sha256(), &sha256(&bytes));
    }
}

fn a_request_needs_an_installation_that_can_answer<B: Backend>(open: impl Fn() -> B) {
    let mailbox = DiagnosticsMailbox::new(open());
    let revoked = enrol(open());
    assert!(open().revoke(revoked).unwrap());
    for id in [Uuid::nil(), revoked] {
        let result = outcome(mailbox.create(id, None, TTL, NOW));
        assert_eq!(result, Err(InstallationNotFound));
        assert_eq!(mailbox.pending(id, NOW).unwrap(), []);
    }
}

fn the_time_to_answer_is_limited<B: Backend>(open: impl Fn() -> B) {
    let mailbox = DiagnosticsMailbox::new(open());
    let one = enrol(open());
    for ttl in [0, TTL + 1, u32::MAX] {
        assert_eq!(
            outcome(mailbox.create(one, None, ttl, NOW)),
            Err(InvalidTtl)
        );
    }
    assert_eq!(mailbox.pending(one, NOW).unwrap(), []);

    for ttl in [1, TTL] {
        let end = NOW + i64::from(ttl);
        let late = mailbox.create(one, None, ttl, NOW).unwrap();
        let in_time = mailbox.create(one, None, ttl, NOW).unwrap();
        let (late, in_time) = (late.request_id, in_time.request_id);
        assert_eq!(mailbox.pending(one, end - 1).unwrap().len(), 2);
        assert_eq!(outcome(mailbox.fetch(late, end - 1)), Err(ResponseNotFound));
        assert_eq!(respond(open(), one, in_time, b"x", end - 1), Ok(()));

        assert_eq!(mailbox.pending(one, end).unwrap(), []);
        assert_eq!(respond(open(), one, late, b"x", end), Err(Expired));
        assert_eq!(outcome(mailbox.fetch(late, end)), Err(Expired));
        // An answer that came in time does not expire with its request.
        assert!(mailbox.fetch(in_time, end).is_ok());
    }
}

fn a_request_is_answered_once<B: Backend>(open: impl Fn() -> B) {
    let mailbox = DiagnosticsMailbox::new(open());
    let one = enrol(open());
    let id = mailbox.create(one, None, TTL, NOW).unwrap().request_id;
    assert_eq!(respond(open(), one, id, b"first", NOW), Ok(()));
    let stored = mailbox.fetch(id, NOW).unwrap();
    // Neither the same answer nor another one, also when the request would have expired.
    for bytes in [b"first".as_slice(), b"second"] {
        for now in [NOW, NOW + 900] {
            let result = respond(open(), one, id, bytes, now);
            assert_eq!(result, Err(AlreadyResponded));
        }
    }
    assert_eq!(mailbox.fetch(id, NOW + 900).unwrap(), stored);
}

fn only_the_owner_sees_and_answers_a_request<B: Backend>(open: impl Fn() -> B) {
    let mailbox = DiagnosticsMailbox::new(open());
    let (one, other) = (enrol(open()), enrol(open()));
    let request = mailbox.create(one, None, TTL, NOW).unwrap();
    let id = request.request_id;
    assert_eq!(mailbox.pending(other, NOW).unwrap(), []);
    // The nil id is what an unknown request is compared with.
    let cases = [(other, id), (Uuid::nil(), id), (one, other)];
    for (installation, id) in cases.into_iter().chain([(Uuid::nil(), Uuid::nil())]) {
        let result = respond(open(), installation, id, b"x", NOW);
        assert_eq!(result, Err(RequestNotFound));
    }
    assert_eq!(outcome(mailbox.fetch(other, NOW)), Err(RequestNotFound));
    // None of that used the request up.
    assert_eq!(mailbox.pending(one, NOW).unwrap(), [request]);
    assert_eq!(respond(open(), one, id, b"x", NOW), Ok(()));
    // Another one is not told that it was answered or that it expired.
    for now in [NOW, NOW + 900] {
        let result = respond(open(), other, id, b"x", now);
        assert_eq!(result, Err(RequestNotFound));
    }
}

fn a_bundle_needs_a_valid_size_and_hash<B: Backend>(open: impl Fn() -> B) {
    let mailbox = DiagnosticsMailbox::new(open());
    let one = enrol(open());
    let request = mailbox.create(one, None, TTL, NOW).unwrap();
    let id = request.request_id;
    for size in [0, MAX_DIAGNOSTICS_BYTES + 1] {
        let result = respond(open(), one, id, &vec![1; size], NOW);
        assert_eq!(result, Err(InvalidSize));
    }
    let mut wrong = sha256(b"x");
    wrong[31] ^= 1;
    for hash in [wrong, [0; 32], sha256(b"y")] {
        let result = mailbox.respond(one, id, b"x".to_vec(), hash, NOW);
        assert_eq!(outcome(result), Err(HashMismatch));
    }
    assert_eq!(mailbox.pending(one, NOW).unwrap(), [request]);
    assert_eq!(outcome(mailbox.fetch(id, NOW)), Err(ResponseNotFound));
    assert_eq!(respond(open(), one, id, b"x", NOW), Ok(()));
}

fn one_of_simultaneous_answers_is_stored<B: Backend>(open: impl Fn() -> B) {
    const THREADS: u8 = 6;
    let mailbox = DiagnosticsMailbox::new(open());
    let one = enrol(open());
    let backends: Vec<_> = (0..THREADS).map(|_| open()).collect();
    for _ in 0..10 {
        let id = mailbox.create(one, None, TTL, NOW).unwrap().request_id;
        let barrier = Barrier::new(THREADS.into());
        let results: Vec<_> = scope(|scope| {
            let threads: Vec<_> = (0..THREADS)
                .zip(&backends)
                .map(|(n, backend)| {
                    let barrier = &barrier;
                    scope.spawn(move || {
                        let bundle = DiagnosticsBundle::new(vec![n; 9], sha256(&[n; 9])).unwrap();
                        barrier.wait();
                        backend.respond_diagnostics(one, id, &bundle, NOW).unwrap()
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let stored = mailbox.fetch(id, NOW).unwrap();
        for (n, result) in (0..THREADS).zip(results) {
            let expected = match stored.bundle.bytes() == [n; 9] {
                true => Ok(()),
                false => Err(AlreadyResponded),
            };
            assert_eq!(result, expected);
        }
    }
}

fn bundles_are_deleted_after_seven_days<B: Backend>(open: impl Fn() -> B) {
    let mailbox = DiagnosticsMailbox::new(open());
    let one = enrol(open());
    let id = mailbox.create(one, None, TTL, NOW).unwrap().request_id;
    // The days are counted from the answer.
    assert_eq!(respond(open(), one, id, b"x", NOW + 10), Ok(()));
    let end = NOW + 10 + WEEK;
    assert!(mailbox.fetch(id, end - 1).is_ok());
    assert_eq!(outcome(mailbox.fetch(id, end)), Err(RequestNotFound));
    // It was deleted and not just hidden, so it is also gone for an earlier time.
    assert_eq!(outcome(mailbox.fetch(id, NOW + 10)), Err(RequestNotFound));
    let result = respond(open(), one, id, b"x", NOW + 10);
    assert_eq!(result, Err(RequestNotFound));
}

/// Every operation deletes what is too old, also of others and when it is refused.
fn unanswered_requests_are_deleted_seven_days_after_they_expired<B: Backend>(open: impl Fn() -> B) {
    type Operation<B> = fn(&DiagnosticsMailbox<B>, Uuid, i64);
    let operations: [Operation<B>; 5] = [
        |mailbox, other, now| assert!(mailbox.create(other, None, 1, now).is_ok()),
        |mailbox, _, now| assert!(mailbox.create(Uuid::nil(), None, 1, now).is_err()),
        |mailbox, other, now| assert!(mailbox.pending(other, now).is_ok()),
        |mailbox, other, now| {
            let result = mailbox.respond(other, Uuid::nil(), b"x".to_vec(), sha256(b"x"), now);
            assert!(result.is_err());
        },
        |mailbox, _, now| assert!(mailbox.fetch(Uuid::nil(), now).is_err()),
    ];
    let mailbox = DiagnosticsMailbox::new(open());
    let (one, other) = (enrol(open()), enrol(open()));
    let end = NOW + 60 + WEEK;
    for operation in operations {
        let id = mailbox.create(one, None, 60, NOW).unwrap().request_id;
        operation(&mailbox, other, end - 1);
        assert_eq!(outcome(mailbox.fetch(id, end - 1)), Err(Expired));
        operation(&mailbox, other, end);
        assert_eq!(outcome(mailbox.fetch(id, NOW)), Err(RequestNotFound));
    }
}

fn nothing_that_can_be_logged_has_the_bundle<B: Backend>(open: impl Fn() -> B) {
    let mailbox = DiagnosticsMailbox::new(open());
    let one = enrol(open());
    let id = mailbox.create(one, None, TTL, NOW).unwrap().request_id;
    assert_eq!(respond(open(), one, id, b"secret", NOW), Ok(()));
    let logged = format!("{:?}", mailbox.fetch(id, NOW).unwrap());
    assert!(logged.contains("DiagnosticsBundle(6 bytes)"), "{logged}");
    assert!(!logged.contains("secret") && !logged.contains("115, 101"));
}

#[test]
fn the_table_has_no_place_for_anything_else() {
    let database = database!(migrated, "the_table_has_no_place_for_anything_else");
    let sql = "SELECT column_name::text FROM information_schema.columns \
               WHERE table_schema = current_schema() AND table_name = 'restmemory_diagnostics' \
               ORDER BY 1";
    let rows = database.connect().query(sql, &[]).unwrap();
    let columns: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
    let expected = [
        "bundle",
        "bundle_sha256",
        "created_at",
        "expires_at",
        "installation_id",
        "request_id",
        "responded_at",
        "run_hash",
    ];
    assert_eq!(columns, expected);
}

#[test]
fn the_rules_also_hold_for_sql() {
    let database = database!(migrated, "the_rules_also_hold_for_sql");
    let mailbox = DiagnosticsMailbox::new(database.backend());
    let one = enrol(database.backend());
    let id = mailbox.create(one, None, TTL, NOW).unwrap().request_id;
    let mut client = database.connect();
    let mut code = |change: &str| {
        let sql = format!("UPDATE restmemory_diagnostics SET {change}");
        let error = client.batch_execute(&sql).unwrap_err();
        error.code().unwrap().code().to_string()
    };
    let answer = |at: &str, bundle: &str, hash: &str| {
        format!("responded_at = {at}, bundle = {bundle}, bundle_sha256 = {hash}")
    };
    // A check is violated.
    for change in [
        answer("created_at", "'x'", "sha256('y')"),
        answer("created_at", "''", "sha256('')"),
        answer("created_at", "'x'", "NULL"),
        answer("expires_at", "'x'", "sha256('x')"),
        answer(
            "created_at",
            "convert_to(repeat('x', 262145), 'UTF8')",
            "sha256(convert_to(repeat('x', 262145), 'UTF8'))",
        ),
    ] {
        assert_eq!(code(&change), "23514", "{change}");
    }
    // The trigger refuses.
    assert_eq!(code("expires_at = expires_at - 1"), "23001");
    assert_eq!(respond(database.backend(), one, id, b"x", NOW), Ok(()));
    let again = answer("created_at", "'y'", "sha256('y')");
    let undo = answer("NULL", "NULL", "NULL");
    for change in [again, undo, "run_hash = sha256('x')".into()] {
        assert_eq!(code(&change), "23001", "{change}");
    }
    assert_eq!(mailbox.fetch(id, NOW).unwrap().bundle.bytes(), b"x");
}

#[test]
fn an_answer_that_waited_for_another_is_refused() {
    let database = database!(migrated, "an_answer_that_waited_for_another_is_refused");
    let mailbox = DiagnosticsMailbox::new(database.backend());
    let one = enrol(database.backend());
    let id = mailbox.create(one, None, TTL, NOW).unwrap().request_id;
    let mut client = database.connect();
    let mut first = client.transaction().unwrap();
    let sql = "UPDATE restmemory_diagnostics \
               SET responded_at = created_at, bundle = 'first', bundle_sha256 = sha256('first')";
    first.execute(sql, &[]).unwrap();
    scope(|scope| {
        let waiting = scope.spawn(|| respond(database.backend(), one, id, b"second", NOW));
        database.wait_for_blocked(1);
        first.commit().unwrap();
        assert_eq!(waiting.join().unwrap(), Err(AlreadyResponded));
    });
    assert_eq!(mailbox.fetch(id, NOW).unwrap().bundle.bytes(), b"first");
}

/// Another call that is deleting the same rows holds up nothing, and they are not returned.
#[test]
fn deleting_does_not_wait_and_hides_what_is_left() {
    let database = database!(migrated, "deleting_does_not_wait_and_hides_what_is_left");
    let mailbox = DiagnosticsMailbox::new(database.backend());
    let one = enrol(database.backend());
    let id = mailbox.create(one, None, TTL, NOW).unwrap().request_id;
    assert_eq!(respond(database.backend(), one, id, b"x", NOW), Ok(()));
    let mut client = database.connect();
    let mut deleting = client.transaction().unwrap();
    let sql = "DELETE FROM restmemory_diagnostics";
    assert_eq!(deleting.execute(sql, &[]).unwrap(), 1);
    let result = outcome(mailbox.fetch(id, NOW + WEEK));
    assert_eq!(result, Err(RequestNotFound));
    deleting.rollback().unwrap();
    assert!(mailbox.fetch(id, NOW).is_ok());
}
