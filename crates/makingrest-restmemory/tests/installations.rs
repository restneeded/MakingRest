//! Installations in memory and in PostgreSQL. Every scenario runs on both, and `open` makes a
//! new backend for the same store, as another process would have. See `database/mod.rs` for how
//! to name a server.

#[macro_use]
mod database;

use database::Database;
use makingrest_restmemory::*;
use serde_json::json;
use std::collections::HashSet;
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::scope;

trait Backend: ArtifactBackend + InstallationBackend + Send + Sync {}
impl<B: ArtifactBackend + InstallationBackend + Send + Sync> Backend for B {}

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
    an_enrolment_is_random_and_survives_reopening,
    a_token_only_works_with_the_key_it_was_hashed_with,
    authenticating_admits_nothing,
    a_wrong_token_is_denied_and_uses_nothing_up,
    a_revocation_is_permanent_and_only_for_one,
    a_nonce_works_once_for_as_long_as_its_time_is_accepted,
    the_time_has_to_be_near_that_of_the_server,
    the_limits_look_back_from_now,
    a_denied_submission_reaches_no_artifacts,
    an_admitted_submission_counts_even_if_it_is_rejected,
    only_unverified_artifacts_reach_the_ledger,
    simultaneous_requests_cannot_share_a_nonce_or_exceed_a_limit,
    nothing_is_admitted_after_a_simultaneous_revocation_returns,
    nothing_that_can_be_logged_has_the_token,
}

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;
const MANY: Limits = Limits {
    per_minute: 1_000_000,
    per_day: 1_000_000,
};

fn key() -> TokenHashKey {
    TokenHashKey::from_bytes(&[7; 32])
}

fn registry<B: Backend>(backend: B) -> InstallationRegistry<B> {
    InstallationRegistry::new(backend, MANY, key())
}

/// A request at [`NOW`] with a nonce that no other has.
fn request(from: &Enrolment) -> SubmissionRequest {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nonce = u128::from(NEXT.fetch_add(1, Ordering::Relaxed));
    SubmissionRequest {
        installation_id: from.installation_id,
        token: from.token.clone(),
        nonce: nonce.to_be_bytes(),
        timestamp: NOW,
    }
}

fn at(mut request: SubmissionRequest, timestamp: i64) -> SubmissionRequest {
    request.timestamp = timestamp;
    request
}

fn with_token(mut request: SubmissionRequest, token: &str) -> SubmissionRequest {
    request.token = InstallationToken::new(token);
    request
}

/// The outcome, where anything but a denial is a failure of the test.
#[track_caller]
fn outcome(result: Result<(), Error>) -> Result<(), Denied> {
    result.map_err(|error| match error {
        Error::Denied(denied) => denied,
        error => panic!("{error:?}"),
    })
}

fn artifact(revision: u64) -> String {
    json!({
        "schema_version": 1,
        "game_slug": "example-game",
        "binary_sha256": "a".repeat(64),
        "module_name": "game-win64.exe",
        "arch": "x86_64",
        "byte_size": 4096,
        "engine": "unreal",
        "artifact_role": "camera",
        "artifact_key": "camera/view_matrix",
        "artifact_value": {"offset": revision * 16, "rows": 4, "columns": 4},
        "evidence_digest": format!("{revision:064x}"),
        "revision": revision,
        "supersedes": (revision > 1).then(|| revision - 1),
        "readiness": "implemented_but_live_unverified",
        "valid_from": null,
        "valid_until": null,
    })
    .to_string()
}

fn an_enrolment_is_random_and_survives_reopening<B: Backend>(open: impl Fn() -> B) {
    let enrolled: Vec<_> = (0..20).map(|_| registry(open()).enrol().unwrap()).collect();
    let ids: HashSet<_> = enrolled.iter().map(|e| e.installation_id).collect();
    let tokens: HashSet<_> = enrolled.iter().map(|e| e.token.expose()).collect();
    assert_eq!((ids.len(), tokens.len()), (20, 20));
    for one in &enrolled {
        assert_eq!(one.installation_id.get_version_num(), 4);
        let token = one.token.expose();
        assert!(token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()));
        let request = request(one);
        assert_eq!(outcome(registry(open()).admit(&request, NOW)), Ok(()));
        let again = registry(open()).admit(&request, NOW);
        assert_eq!(outcome(again), Err(Denied::Replayed));
    }
    // The same id a second time neither works nor changes the first.
    let hash = TokenHash::from_bytes([0; 32]);
    assert!(open().enrol(enrolled[0].installation_id, &hash).is_err());
    let after = registry(open()).admit(&request(&enrolled[0]), NOW);
    assert_eq!(outcome(after), Ok(()));
}

fn a_token_only_works_with_the_key_it_was_hashed_with<B: Backend>(open: impl Fn() -> B) {
    let one = registry(open()).enrol().unwrap();
    let other = TokenHashKey::from_hex(&"08".repeat(32)).unwrap();
    let other = InstallationRegistry::new(open(), MANY, other);
    let result = other.admit(&request(&one), NOW);
    assert_eq!(outcome(result), Err(Denied::Unauthorized));
    let same = TokenHashKey::from_hex(&"07".repeat(32)).unwrap();
    let same = InstallationRegistry::new(open(), MANY, same);
    assert_eq!(outcome(same.admit(&request(&one), NOW)), Ok(()));
    assert_eq!(format!("{:?}", key()), "TokenHashKey(redacted)");
    for bad in ["", "07", &"0".repeat(63), &"0".repeat(65), &"A".repeat(64)] {
        assert!(TokenHashKey::from_hex(bad).is_none(), "{bad}");
    }
}

fn authenticating_admits_nothing<B: Backend>(open: impl Fn() -> B) {
    let limits = Limits {
        per_minute: 1,
        per_day: 1,
    };
    let registry = InstallationRegistry::new(open(), limits, key());
    let one = registry.enrol().unwrap();
    let id = one.installation_id;
    let wrong = InstallationToken::new("x");
    for _ in 0..3 {
        assert_eq!(outcome(registry.authenticate(id, &one.token)), Ok(()));
        let unauthorized = Err(Denied::Unauthorized);
        assert_eq!(outcome(registry.authenticate(id, &wrong)), unauthorized);
        let unknown = registry.authenticate(Uuid::from_u128(1), &one.token);
        assert_eq!(outcome(unknown), unauthorized);
    }
    assert_eq!(outcome(registry.admit(&request(&one), NOW)), Ok(()));
    registry.revoke(id).unwrap();
    let revoked = registry.authenticate(id, &one.token);
    assert_eq!(outcome(revoked), Err(Denied::Revoked));
}

fn a_wrong_token_is_denied_and_uses_nothing_up<B: Backend>(open: impl Fn() -> B) {
    let limits = Limits {
        per_minute: 1,
        per_day: 1,
    };
    let registry = InstallationRegistry::new(open(), limits, key());
    let (one, other) = (registry.enrol().unwrap(), registry.enrol().unwrap());
    let right = request(&one);
    let token = one.token.expose();
    let mut last_differs = token[..63].to_string();
    last_differs.push(if token.ends_with('0') { '1' } else { '0' });
    for wrong in [
        "",
        &token[..63],
        &last_differs,
        &format!("{token} "),
        &format!("{token}\0"),
        &format!("G{}", &token[1..]),
        other.token.expose(),
        &"0".repeat(64),
        &"x".repeat(100_000),
    ] {
        let result = registry.admit(&with_token(right.clone(), wrong), NOW);
        assert_eq!(outcome(result), Err(Denied::Unauthorized));
    }
    let mut unknown = right.clone();
    unknown.installation_id = Uuid::from_u128(1);
    let result = registry.admit(&unknown, NOW);
    assert_eq!(outcome(result), Err(Denied::Unauthorized));
    // Nothing else about the request is told to someone without the token.
    let old = at(with_token(right.clone(), "x"), 0);
    let result = registry.admit(&old, NOW);
    assert_eq!(outcome(result), Err(Denied::Unauthorized));

    assert_eq!(outcome(registry.admit(&right, NOW)), Ok(()));
}

fn a_revocation_is_permanent_and_only_for_one<B: Backend>(open: impl Fn() -> B) {
    let registry = registry(open());
    let (one, other) = (registry.enrol().unwrap(), registry.enrol().unwrap());
    assert!(!registry.revoke(Uuid::from_u128(1)).unwrap());
    assert_eq!(outcome(registry.admit(&request(&one), NOW)), Ok(()));
    assert!(registry.revoke(one.installation_id).unwrap());
    assert!(registry.revoke(one.installation_id).unwrap());
    let reopened = InstallationRegistry::new(open(), MANY, key());
    for registry in [&registry, &reopened] {
        let result = registry.admit(&request(&one), NOW);
        assert_eq!(outcome(result), Err(Denied::Revoked));
        // Only the owner of the token learns that it was revoked.
        let result = registry.admit(&with_token(request(&one), "x"), NOW);
        assert_eq!(outcome(result), Err(Denied::Unauthorized));
        assert_eq!(outcome(registry.admit(&request(&other), NOW)), Ok(()));
    }
}

fn a_nonce_works_once_for_as_long_as_its_time_is_accepted<B: Backend>(open: impl Fn() -> B) {
    let registry = registry(open());
    let (one, other) = (registry.enrol().unwrap(), registry.enrol().unwrap());
    // As far in the future as it can be, so that it is accepted for as long as possible.
    let first = at(request(&one), NOW + TIMESTAMP_WINDOW);
    assert_eq!(outcome(registry.admit(&first, NOW)), Ok(()));
    let end = NOW + 2 * TIMESTAMP_WINDOW;
    for (now, expected) in [
        (NOW, Denied::Replayed),
        (end, Denied::Replayed),
        (end + 1, Denied::TimestampOutOfWindow),
        (NOW + 2 * DAY, Denied::TimestampOutOfWindow),
    ] {
        // Other requests in between, which make the backend forget what is old.
        let next = at(request(&one), now);
        assert_eq!(outcome(registry.admit(&next, now)), Ok(()));
        assert_eq!(outcome(registry.admit(&first, now)), Err(expected));
    }
    // A new time does not make a used nonce new.
    let used = at(request(&other), NOW);
    assert_eq!(outcome(registry.admit(&used, NOW)), Ok(()));
    let changed = at(used.clone(), NOW + 1);
    assert_eq!(
        outcome(registry.admit(&changed, NOW)),
        Err(Denied::Replayed)
    );
    // It is only used for the installation that used it.
    let mut same = request(&one);
    same.nonce = used.nonce;
    assert_eq!(outcome(registry.admit(&same, NOW)), Ok(()));
}

fn the_time_has_to_be_near_that_of_the_server<B: Backend>(open: impl Fn() -> B) {
    let registry = registry(open());
    let one = registry.enrol().unwrap();
    for (difference, near) in [
        (0, true),
        (TIMESTAMP_WINDOW, true),
        (-TIMESTAMP_WINDOW, true),
        (TIMESTAMP_WINDOW + 1, false),
        (-TIMESTAMP_WINDOW - 1, false),
    ] {
        let result = registry.admit(&at(request(&one), NOW + difference), NOW);
        let expected = near.then_some(()).ok_or(Denied::TimestampOutOfWindow);
        assert_eq!(outcome(result), expected, "{difference}");
    }
    for (time, now) in [
        (i64::MIN, NOW),
        (i64::MAX, NOW),
        (i64::MIN, i64::MAX),
        (i64::MAX, i64::MIN),
    ] {
        let result = registry.admit(&at(request(&one), time), now);
        assert_eq!(outcome(result), Err(Denied::TimestampOutOfWindow));
    }
}

fn the_limits_look_back_from_now<B: Backend>(open: impl Fn() -> B) {
    let limits = Limits {
        per_minute: 3,
        per_day: 5,
    };
    let registry = InstallationRegistry::new(open(), limits, key());
    let (one, other) = (registry.enrol().unwrap(), registry.enrol().unwrap());
    let admit = |now| outcome(registry.admit(&at(request(&one), now), now));
    for second in [0, 10, 20] {
        assert_eq!(admit(NOW + second), Ok(()));
    }
    let refused = at(request(&one), NOW + 59);
    let limited = Err(Denied::RateLimited);
    assert_eq!(outcome(registry.admit(&refused, NOW + 59)), limited);
    // Others have limits of their own, and another backend sees the same counts.
    let others = at(request(&other), NOW + 59);
    assert_eq!(outcome(registry.admit(&others, NOW + 59)), Ok(()));
    let reopened = InstallationRegistry::new(open(), limits, key());
    assert_eq!(outcome(reopened.admit(&refused, NOW + 59)), limited);
    // The first is a minute old now. What was refused did not count and can be sent again.
    assert_eq!(outcome(registry.admit(&refused, NOW + 60)), Ok(()));
    assert_eq!(admit(NOW + 69), limited);
    assert_eq!(admit(NOW + 70), Ok(()));

    let exceeded = Err(Denied::QuotaExceeded);
    assert_eq!(admit(NOW + 1000), exceeded);
    assert_eq!(admit(NOW + DAY - 1), exceeded);
    assert_eq!(admit(NOW + DAY), Ok(()));
    assert_eq!(admit(NOW + DAY), exceeded);
    assert_eq!(admit(NOW + DAY + 10), Ok(()));
}

/// Artifact storage that must not be used.
struct Untouchable;

impl ArtifactBackend for Untouchable {
    fn history(&self, _: &ArtifactSlot) -> Result<Vec<SealedArtifact>, BackendError> {
        panic!("artifacts were used")
    }
    fn heads(&self, _: &ArtifactQuery) -> Result<Vec<SealedArtifact>, BackendError> {
        panic!("artifacts were used")
    }
    fn artifact(&self, _: &ContentHash) -> Result<Option<SealedArtifact>, BackendError> {
        panic!("artifacts were used")
    }
    fn append(&self, _: &SealedArtifact) -> Result<Append, BackendError> {
        panic!("artifacts were used")
    }
    fn snapshot_source(&self) -> Result<SnapshotSource, BackendError> {
        panic!("artifacts were used")
    }
    fn snapshot(&self, _: u64) -> Result<Option<SignedSnapshot>, BackendError> {
        panic!("artifacts were used")
    }
    fn latest_snapshot(&self) -> Result<Option<SignedSnapshot>, BackendError> {
        panic!("artifacts were used")
    }
    fn append_snapshot(
        &self,
        _: &SignedSnapshot,
        _: u64,
        _: u64,
    ) -> Result<AppendSnapshot, BackendError> {
        panic!("artifacts were used")
    }
    fn publishing_paused(&self) -> Result<bool, BackendError> {
        panic!("artifacts were used")
    }
    fn set_publishing_paused(&self, _: bool) -> Result<(), BackendError> {
        panic!("artifacts were used")
    }
}

fn a_denied_submission_reaches_no_artifacts<B: Backend>(open: impl Fn() -> B) {
    let limited = |per_minute, per_day| {
        let limits = Limits {
            per_minute,
            per_day,
        };
        InstallationRegistry::new(open(), limits, key())
    };
    let registry = registry(open());
    let (one, revoked) = (registry.enrol().unwrap(), registry.enrol().unwrap());
    registry.revoke(revoked.installation_id).unwrap();
    let used = request(&one);
    registry.admit(&used, NOW).unwrap();
    let wrong = with_token(request(&one), "x");
    let before = open().snapshot_source().unwrap();
    for (registry, request, expected) in [
        (&registry, wrong, Denied::Unauthorized),
        (&registry, request(&revoked), Denied::Revoked),
        (
            &registry,
            at(request(&one), 0),
            Denied::TimestampOutOfWindow,
        ),
        (&registry, used, Denied::Replayed),
        (&limited(1, 9), request(&one), Denied::RateLimited),
        (&limited(9, 1), request(&one), Denied::QuotaExceeded),
        (&limited(0, 9), request(&one), Denied::RateLimited),
    ] {
        for text in [&artifact(1), "not an artifact"] {
            let untouchable = RestMemory::new(Untouchable);
            let result = registry.submit_json(&untouchable, &request, NOW, 0, text);
            assert_eq!(outcome(result.map(drop)), Err(expected));
            let real = RestMemory::new(open());
            let result = registry.submit_json(&real, &request, NOW, 0, text);
            assert_eq!(outcome(result.map(drop)), Err(expected));
        }
    }
    assert_eq!(open().snapshot_source().unwrap(), before);
}

fn an_admitted_submission_counts_even_if_it_is_rejected<B: Backend>(open: impl Fn() -> B) {
    let limits = Limits {
        per_minute: 5,
        per_day: 5,
    };
    let registry = InstallationRegistry::new(open(), limits, key());
    let memory = RestMemory::new(open());
    let one = registry.enrol().unwrap();
    let submit = |expected: u64, text: &str| {
        registry.submit_json(&memory, &request(&one), NOW, expected, text)
    };
    let stored = submit(0, &artifact(1)).unwrap();
    assert_eq!(memory.current(&stored.slot()).unwrap(), Some(stored));
    let conflict = submit(0, &artifact(1));
    assert!(matches!(conflict, Err(Error::Conflict { .. })));
    assert!(matches!(submit(0, "{}"), Err(Error::Artifact(_))));
    memory.pause_publishing().unwrap();
    let paused = submit(1, &artifact(2));
    assert!(matches!(paused, Err(Error::PublishingPaused)));
    memory.resume_publishing().unwrap();
    submit(1, &artifact(2)).unwrap();
    let last = submit(2, &artifact(3));
    assert_eq!(outcome(last.map(drop)), Err(Denied::RateLimited));
}

fn only_unverified_artifacts_reach_the_ledger<B: Backend>(open: impl Fn() -> B) {
    let registry = registry(open());
    let memory = RestMemory::new(open());
    let one = registry.enrol().unwrap();
    let submit = |text: &str| registry.submit_json(&memory, &request(&one), NOW, 1, text);
    let with = |readiness: &str| artifact(2).replace("implemented_but_live_unverified", readiness);
    memory.submit_json(0, &artifact(1)).unwrap();
    let before = open().snapshot_source().unwrap();
    for readiness in ["validated", "stale", "retracted"] {
        let result = submit(&with(readiness));
        assert!(
            matches!(&result, Err(Error::UnsupportedReadiness(r)) if r.as_str() == readiness),
            "{result:?}"
        );
        assert_eq!(open().snapshot_source().unwrap(), before);
    }
    // A pause is reported first.
    memory.pause_publishing().unwrap();
    let paused = submit(&with("validated"));
    assert!(matches!(paused, Err(Error::PublishingPaused)));
    memory.resume_publishing().unwrap();
    // The same artifact is stored for a trusted caller.
    memory.submit_json(1, &with("validated")).unwrap();
}

fn simultaneous_requests_cannot_share_a_nonce_or_exceed_a_limit<B: Backend>(
    open: impl Fn() -> B + Sync,
) {
    const THREADS: usize = 8;
    let together = |limits, requests: Vec<SubmissionRequest>| -> Vec<Result<(), Denied>> {
        let barrier = Barrier::new(THREADS);
        scope(|scope| {
            let threads: Vec<_> = requests
                .iter()
                .map(|request| {
                    let (open, barrier) = (&open, &barrier);
                    scope.spawn(move || {
                        let registry = InstallationRegistry::new(open(), limits, key());
                        barrier.wait();
                        outcome(registry.admit(request, NOW))
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        })
    };
    let count = |results: &[Result<(), Denied>], expected| {
        results.iter().filter(|result| **result == expected).count()
    };
    let enrol = || registry(open()).enrol().unwrap();
    for _ in 0..10 {
        let results = together(MANY, vec![request(&enrol()); THREADS]);
        assert_eq!(count(&results, Ok(())), 1);
        assert_eq!(count(&results, Err(Denied::Replayed)), THREADS - 1);

        for (per_minute, per_day, denied) in
            [(5, 9, Denied::RateLimited), (9, 5, Denied::QuotaExceeded)]
        {
            let limits = Limits {
                per_minute,
                per_day,
            };
            let one = enrol();
            let results = together(limits, (0..THREADS).map(|_| request(&one)).collect());
            assert_eq!(count(&results, Ok(())), 5);
            assert_eq!(count(&results, Err(denied)), THREADS - 5);
        }
    }
}

fn nothing_is_admitted_after_a_simultaneous_revocation_returns<B: Backend>(
    open: impl Fn() -> B + Sync,
) {
    let registry = registry(open());
    let one = registry.enrol().unwrap();
    let returned = AtomicBool::new(false);
    let barrier = Barrier::new(5);
    let admitted: u32 = scope(|scope| {
        let threads: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let registry = InstallationRegistry::new(open(), MANY, key());
                    let mut admitted = 0;
                    // Before the barrier, so that some are admitted for sure.
                    for round in 0.. {
                        if round == 5 {
                            barrier.wait();
                        }
                        let was_revoked = returned.load(Ordering::SeqCst);
                        match outcome(registry.admit(&request(&one), NOW)) {
                            Ok(()) => assert!(!was_revoked, "admitted after the revocation"),
                            Err(Denied::Revoked) => break,
                            Err(denied) => panic!("{denied:?}"),
                        }
                        admitted += 1;
                    }
                    admitted
                })
            })
            .collect();
        barrier.wait();
        registry.revoke(one.installation_id).unwrap();
        returned.store(true, Ordering::SeqCst);
        threads.into_iter().map(|t| t.join().unwrap()).sum()
    });
    assert!(admitted >= 20);
}

fn nothing_that_can_be_logged_has_the_token<B: Backend>(open: impl Fn() -> B) {
    let registry = registry(open());
    let memory = RestMemory::new(open());
    let one = registry.enrol().unwrap();
    let token = one.token.expose();
    let used = request(&one);
    let mut logged = vec![format!("{one:?} {used:?} {:?}", one.token)];
    let mut submit = |request: &SubmissionRequest, text: &str| {
        let result = registry.submit_json(&memory, request, NOW, 0, text);
        if let Err(error) = &result {
            logged.push(error.to_string());
        }
        logged.push(format!("{result:?}"));
    };
    submit(&used, &artifact(1));
    submit(&used, &artifact(1));
    submit(&request(&one), &artifact(1));
    submit(&at(request(&one), 0), &artifact(1));
    // The token in the wrong place.
    submit(&request(&one), token);
    submit(&request(&one), &json!({ token: token }).to_string());
    let wrong = format!("{token}x");
    submit(&with_token(request(&one), &wrong), &artifact(1));
    registry.revoke(one.installation_id).unwrap();
    submit(&request(&one), &artifact(1));
    let hash = TokenHash::from_bytes([7; 32]);
    let error = open().enrol(one.installation_id, &hash).unwrap_err();
    logged.push(format!("{error} {error:?} {hash:?}"));
    for text in logged {
        assert!(!text.contains(token), "a token was logged");
    }
}

#[test]
fn only_the_hash_of_a_token_is_stored() {
    let database = database!(migrated, "only_the_hash_of_a_token_is_stored");
    let registry = registry(database.backend());
    let one = registry.enrol().unwrap();
    registry.admit(&request(&one), NOW).unwrap();
    let mut client = database.connect();
    let token = one.token.expose();
    // HMAC-SHA256 as RFC 2104 defines it, so that a copy of the table is not enough to add a
    // token to another one.
    let pad = |byte: u8| {
        let mut block = [byte; 64];
        block[..32].iter_mut().for_each(|b| *b ^= 7);
        block.to_vec()
    };
    let sql = "SELECT token_hash = sha256($3 || sha256($2 || convert_to($1, 'UTF8'))), \
               token_hash = sha256(convert_to($1, 'UTF8')) \
               FROM restmemory_installations WHERE installation_id = $4";
    let row = client.query_one(sql, &[&token, &pad(0x36), &pad(0x5c), &one.installation_id]);
    let row = row.unwrap();
    assert_eq!((row.get(0), row.get(1)), (true, false));

    // These are all the columns, so there is no other place for it or for personal data.
    let sql = "SELECT table_name || '.' || column_name FROM information_schema.columns \
               WHERE table_schema = current_schema() AND table_name IN \
               ('restmemory_installations', 'restmemory_admissions') ORDER BY 1";
    let rows = client.query(sql, &[]).unwrap();
    let columns: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
    assert_eq!(
        columns,
        [
            "restmemory_admissions.admitted_at",
            "restmemory_admissions.installation_id",
            "restmemory_admissions.nonce",
            "restmemory_installations.installation_id",
            "restmemory_installations.revoked",
            "restmemory_installations.token_hash",
        ]
    );
}

#[test]
fn a_database_with_artifacts_is_upgraded() {
    let database = database!(empty, "a_database_with_artifacts_is_upgraded");
    let mut client = database.connect();
    // As version 1 of the program left it.
    let first = include_str!("../migrations/0001_artifact_ledger.sql");
    client.batch_execute(first).unwrap();
    let applied = "CREATE TABLE restmemory_migrations \
                   (version integer PRIMARY KEY, applied_at timestamptz NOT NULL DEFAULT now()); \
                   INSERT INTO restmemory_migrations (version) VALUES (1)";
    client.batch_execute(applied).unwrap();
    database.open().submit_json(0, &artifact(1)).unwrap();
    let before = database.stored();

    PostgresBackend::migrate(&mut client).unwrap();
    let one = registry(database.backend()).enrol().unwrap();
    PostgresBackend::migrate(&mut client).unwrap();
    assert_eq!(database.stored(), before);
    let registry = registry(database.backend());
    let result = registry.submit_json(&database.open(), &request(&one), NOW, 1, &artifact(2));
    assert_eq!(result.unwrap().envelope().revision, 2);
}

#[test]
fn old_admissions_are_deleted() {
    let database = database!(migrated, "old_admissions_are_deleted");
    let registry = registry(database.backend());
    let one = registry.enrol().unwrap();
    for now in [NOW, NOW + 1, NOW + DAY] {
        registry.admit(&at(request(&one), now), now).unwrap();
    }
    let sql = "SELECT admitted_at FROM restmemory_admissions ORDER BY 1";
    let rows = database.connect().query(sql, &[]).unwrap();
    let times: Vec<i64> = rows.iter().map(|row| row.get(0)).collect();
    assert_eq!(times, [NOW + 1, NOW + DAY]);
}

#[test]
fn an_installation_can_only_be_revoked_with_sql() {
    let database = database!(migrated, "an_installation_can_only_be_revoked_with_sql");
    let registry = registry(database.backend());
    let one = registry.enrol().unwrap();
    registry.revoke(one.installation_id).unwrap();
    let mut client = database.connect();
    for change in [
        "revoked = false",
        "token_hash = sha256('x')",
        "installation_id = '00000000-0000-4000-8000-000000000000'",
    ] {
        let sql = format!("UPDATE restmemory_installations SET {change}");
        let error = client.batch_execute(&sql).unwrap_err();
        assert_eq!(error.code().unwrap().code(), "23001", "{error:?}");
    }
    let result = registry.admit(&request(&one), NOW);
    assert_eq!(outcome(result), Err(Denied::Revoked));
}

#[test]
fn a_request_that_waited_for_a_revocation_is_denied() {
    let database = database!(migrated, "a_request_that_waited_for_a_revocation_is_denied");
    let registry = registry(database.backend());
    let (one, other) = (registry.enrol().unwrap(), registry.enrol().unwrap());
    let mut client = database.connect();
    let mut revoking = client.transaction().unwrap();
    let sql = "UPDATE restmemory_installations SET revoked = true WHERE installation_id = $1";
    revoking.execute(sql, &[&one.installation_id]).unwrap();
    scope(|scope| {
        let waiting = scope.spawn(|| {
            let registry = InstallationRegistry::new(database.backend(), MANY, key());
            outcome(registry.admit(&request(&one), NOW))
        });
        database.wait_for_blocked(1);
        // Neither a wrong token nor another installation waits.
        let wrong = registry.admit(&with_token(request(&one), "x"), NOW);
        assert_eq!(outcome(wrong), Err(Denied::Unauthorized));
        assert_eq!(outcome(registry.admit(&request(&other), NOW)), Ok(()));
        assert!(!waiting.is_finished());
        revoking.commit().unwrap();
        assert_eq!(waiting.join().unwrap(), Err(Denied::Revoked));
    });
}
