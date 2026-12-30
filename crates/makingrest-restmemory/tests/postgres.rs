//! `PostgresBackend` on a real server. `RESTMEMORY_DATABASE_URL` names a database whose user may
//! create schemas, such as `postgres://user:password@localhost/test`. Every test makes a schema
//! of its own and drops it. Without the variable they are skipped, but a server that is named
//! and cannot be reached is a failure.

use makingrest_bindb::restmemory::{ArtifactEnvelope, ArtifactRole};
use makingrest_restmemory::*;
use postgres::{Client, Config, NoTls};
use serde_json::{Value, json};
use std::io::Write;
use std::sync::Barrier;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::{scope, sleep};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const URL: &str = "RESTMEMORY_DATABASE_URL";

struct Database {
    config: Config,
    schema: String,
}

impl Database {
    /// An empty schema, or `None` when no database is configured.
    fn empty(test: &str) -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let url = std::env::var(URL).unwrap_or_default();
        if url.is_empty() {
            // Not with `eprintln!`, which is hidden when the test passes.
            let message = format!("SKIPPED {test}: {URL} is not set, no PostgreSQL was tested\n");
            std::io::stderr().write_all(message.as_bytes()).unwrap();
            return None;
        }
        let mut config: Config = url.parse().expect("RESTMEMORY_DATABASE_URL is not valid");
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let schema = format!(
            "restmemory_test_{}_{}_{}",
            std::process::id(),
            time.as_millis(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        config.connect_timeout(Duration::from_secs(10));
        config.application_name(&schema);
        // A test that would wait for a lock forever fails instead.
        config.options(&format!("-c search_path={schema} -c lock_timeout=30s"));
        let database = Self { config, schema };
        let create = format!("CREATE SCHEMA {}", database.schema);
        database.connect().batch_execute(&create).unwrap();
        Some(database)
    }

    fn migrated(test: &str) -> Option<Self> {
        let database = Self::empty(test)?;
        PostgresBackend::migrate(&mut database.connect()).unwrap();
        Some(database)
    }

    fn connect(&self) -> Client {
        let client = self.config.connect(NoTls);
        client.expect("the server of RESTMEMORY_DATABASE_URL cannot be used")
    }

    fn backend(&self) -> PostgresBackend {
        PostgresBackend::new(self.connect())
    }

    /// With a connection of its own, as another process would have.
    fn open(&self) -> RestMemory<PostgresBackend> {
        RestMemory::new(self.backend())
    }

    /// All heads and retractions, and a version that counts everything that is stored.
    fn stored(&self) -> SnapshotSource {
        self.backend().snapshot_source().unwrap()
    }

    /// Returns once `count` connections of this test wait for a lock.
    fn wait_for_blocked(&self, count: i64) {
        let mut client = self.connect();
        let start = Instant::now();
        let sql = "SELECT count(*) FROM pg_stat_activity \
                   WHERE application_name = $1 AND wait_event_type = 'Lock'";
        while client
            .query_one(sql, &[&self.schema])
            .unwrap()
            .get::<_, i64>(0)
            != count
        {
            assert!(start.elapsed().as_secs() < 20, "nothing waits for a lock");
            sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if let Ok(mut client) = self.config.connect(NoTls) {
            let _ = client.batch_execute(&format!("DROP SCHEMA {} CASCADE", self.schema));
        }
    }
}

/// Skips the test when there is no database.
macro_rules! database {
    ($make:ident, $test:literal) => {
        match Database::$make($test) {
            Some(database) => database,
            None => return,
        }
    };
}

fn binary() -> String {
    "a".repeat(64)
}

fn camera(revision: u64, readiness: &str) -> Value {
    json!({
        "schema_version": 1,
        "game_slug": "example-game",
        "binary_sha256": binary(),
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
        "readiness": readiness,
        "valid_from": null,
        "valid_until": null,
    })
}

fn with(mut artifact: Value, changes: Value) -> Value {
    for (field, value) in changes.as_object().unwrap() {
        artifact[field] = value.clone();
    }
    artifact
}

fn player(revision: u64, readiness: &str) -> Value {
    let slot = json!({"artifact_role": "local_player", "artifact_key": "local_player/one"});
    with(camera(revision, readiness), slot)
}

fn keyed(key: u64, revision: u64) -> Value {
    let key = json!({"artifact_key": format!("camera/{key}")});
    with(camera(revision, "validated"), key)
}

fn seal(artifact: &Value) -> SealedArtifact {
    let envelope = ArtifactEnvelope::from_json(&artifact.to_string()).unwrap();
    SealedArtifact::seal(envelope).unwrap()
}

fn submit<B: ArtifactBackend>(
    memory: &RestMemory<B>,
    artifact: &Value,
) -> Result<SealedArtifact, Error> {
    let expected = artifact["revision"].as_u64().unwrap() - 1;
    memory.submit_json(expected, &artifact.to_string())
}

fn revisions<B: ArtifactBackend>(memory: &RestMemory<B>, slot: &ArtifactSlot) -> Vec<u64> {
    let history = memory.history(slot).unwrap();
    history.iter().map(|a| a.envelope().revision).collect()
}

fn signer() -> SnapshotSigner {
    SnapshotSigner::from_seed(&[7; 32])
}

fn manifest(snapshot: &SignedSnapshot) -> SnapshotManifest {
    snapshot.verify(&signer().public_key()).unwrap()
}

#[track_caller]
fn assert_paused<T: std::fmt::Debug>(result: Result<T, Error>) {
    assert!(matches!(result, Err(Error::PublishingPaused)), "{result:?}");
}

#[test]
fn migrating_is_repeatable_and_simultaneous() {
    let database = database!(empty, "migrating_is_repeatable_and_simultaneous");
    let barrier = Barrier::new(4);
    scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let mut client = database.connect();
                barrier.wait();
                PostgresBackend::migrate(&mut client).unwrap();
            });
        }
    });
    let memory = database.open();
    submit(&memory, &camera(1, "validated")).unwrap();
    memory.pause_publishing().unwrap();
    let before = database.stored();
    let mut client = database.connect();
    PostgresBackend::migrate(&mut client).unwrap();
    assert_eq!(database.stored(), before);
    assert!(memory.is_publishing_paused().unwrap());

    let newer = "INSERT INTO restmemory_migrations (version) VALUES (1000)";
    client.batch_execute(newer).unwrap();
    assert!(PostgresBackend::migrate(&mut client).is_err());
}

/// Uses everything there is, and returns all the results as text.
fn exercise<B: ArtifactBackend>(open: impl Fn() -> B) -> Vec<String> {
    let memory = RestMemory::new(open());
    let mut log = Vec::new();
    macro_rules! log {
        ($($result:expr),+ $(,)?) => { $(log.push(format!("{:?}", $result));)+ };
    }
    // The extremes of a float have to come back as the same bits.
    let floats = json!([
        f64::MAX,
        f64::MIN_POSITIVE,
        5e-324,
        0.1,
        -0.0,
        1.0,
        1e21,
        1e-7
    ]);
    let matrix: Vec<_> = (0..16).map(|i| floats[i % 8].clone()).collect();
    let artifacts = [
        camera(2, "validated"),
        camera(1, "validated"),
        camera(1, "validated"),
        player(1, "validated"),
        with(
            camera(2, "validated"),
            json!({"artifact_value": {"matrix": matrix}}),
        ),
        with(
            camera(1, "validated"),
            json!({"binary_sha256": "b".repeat(64)}),
        ),
        with(camera(1, "validated"), json!({"game_slug": "other-game"})),
        with(camera(1, "validated"), json!({"module_name": "other.dll"})),
        with(camera(1, "validated"), json!({"arch": "x86"})),
        with(
            camera(1, "validated"),
            json!({"artifact_role": "visibility"}),
        ),
        // These sort differently in most languages than by their bytes.
        with(camera(1, "validated"), json!({"artifact_key": "camera_/a"})),
        with(camera(1, "validated"), json!({"artifact_key": "camera/b"})),
        with(camera(1, "validated"), json!({"artifact_key": "camera-a"})),
        with(
            camera(1, "validated"),
            json!({"artifact_key": "camera/window", "valid_from": 5, "valid_until": 9}),
        ),
    ];
    let read = |log: &mut Vec<String>| {
        let memory = RestMemory::new(open());
        for artifact in &artifacts {
            let sealed = seal(artifact);
            log.push(format!("{:?}", memory.history(&sealed.slot())));
            log.push(format!("{:?}", memory.artifact(&sealed.hash())));
        }
        for binary in ["a", "b", "c"] {
            let roles = ArtifactRole::ALL.iter().copied().map(Some);
            for role in roles.chain([None]) {
                let query = ArtifactQuery::new(&binary.repeat(64), role).unwrap();
                for purpose in [Purpose::LiveSupport, Purpose::Implementation] {
                    log.push(format!("{:?}", memory.query(&query, purpose, 6)));
                    log.push(format!("{:?}", memory.query(&query, purpose, 9)));
                }
                log.push(format!("{:?}", open().heads(&query)));
            }
        }
        for sequence in [0, 1, 2, 3, 4, 5, u64::MAX] {
            log.push(format!("{:?}", memory.snapshot(sequence)));
        }
        log.push(format!("{:?}", open().snapshot_source()));
        log.push(format!("{:?}", memory.is_publishing_paused()));
    };

    read(&mut log);
    log!(memory.publish(&signer(), 1));
    for artifact in &artifacts {
        log!(submit(&memory, artifact));
    }
    log!(memory.publish(&signer(), 2));
    log!(
        submit(&memory, &player(2, "retracted")),
        submit(&memory, &camera(3, "stale")),
        submit(&memory, &camera(9, "validated")),
        memory.publish(&signer(), 3),
        submit(&memory, &player(3, "validated")),
        memory.rollback(&signer(), 2, 4),
        memory.rollback(&signer(), 9, 4),
    );
    read(&mut log);

    let version = open().snapshot_source().unwrap().version;
    let snapshot = memory.snapshot(4).unwrap().unwrap();
    for (sequence, version) in [(4, version), (6, version), (5, version - 1)] {
        log!(open().append_snapshot(&snapshot, sequence, version));
    }
    log!(memory.pause_publishing(), memory.pause_publishing());
    log!(
        submit(&memory, &player(4, "validated")),
        submit(&memory, &player(4, "retracted")),
        submit(&memory, &player(1, "validated")),
        memory.publish(&signer(), 5),
        memory.rollback(&signer(), 1, 5),
        open().append(&seal(&player(4, "validated"))),
        open().append(&seal(&player(1, "validated"))),
        open().append_snapshot(&snapshot, 5, version),
        open().append_snapshot(&snapshot, 4, version),
    );
    read(&mut log);
    log!(memory.resume_publishing());
    log!(
        submit(&memory, &player(4, "validated")),
        memory.publish(&signer(), 5)
    );
    read(&mut log);
    log
}

#[test]
fn it_behaves_like_the_memory_backend() {
    let database = database!(migrated, "it_behaves_like_the_memory_backend");
    let store = MemoryStore::default();
    let expected = exercise(|| MemoryBackend::open(&store));
    let actual = exercise(|| database.backend());
    assert_eq!(actual.len(), expected.len());
    for (index, (actual, expected)) in actual.iter().zip(&expected).enumerate() {
        assert_eq!(actual, expected, "result {index}");
        assert!(!actual.contains("Backend("), "{actual}");
    }
}

#[test]
fn a_rollback_carries_the_current_retractions() {
    let database = database!(migrated, "a_rollback_carries_the_current_retractions");
    let memory = database.open();
    let camera_1 = submit(&memory, &camera(1, "validated")).unwrap();
    submit(&memory, &player(1, "validated")).unwrap();
    memory.publish(&signer(), 1).unwrap();
    submit(&memory, &camera(2, "validated")).unwrap();
    let retraction = submit(&memory, &player(2, "retracted")).unwrap();
    // It stays current when a newer revision follows.
    submit(&memory, &player(3, "validated")).unwrap();

    let rollback = manifest(&database.open().rollback(&signer(), 1, 2).unwrap());
    assert_eq!(rollback.snapshot_sequence, 2);
    assert_eq!(rollback.artifacts, [camera_1.hash()]);
    assert_eq!(rollback.retractions, [retraction.hash()]);
}

#[test]
fn histories_cannot_be_changed_with_sql() {
    let database = database!(migrated, "histories_cannot_be_changed_with_sql");
    let memory = database.open();
    submit(&memory, &camera(1, "validated")).unwrap();
    memory.publish(&signer(), 1).unwrap();
    let before = database.stored();
    let mut client = database.connect();
    let refuse_all = |client: &mut Client| {
        for sql in [
            "UPDATE restmemory_artifacts SET readiness = 'stale'",
            "UPDATE restmemory_artifacts SET readiness = readiness WHERE false",
            "DELETE FROM restmemory_artifacts",
            "TRUNCATE restmemory_artifacts",
            "TRUNCATE restmemory_artifacts CASCADE",
            "INSERT INTO restmemory_artifacts SELECT * FROM restmemory_artifacts \
             ON CONFLICT (content_hash) DO UPDATE SET readiness = 'stale'",
            "UPDATE restmemory_snapshots SET manifest = ''",
            "DELETE FROM restmemory_snapshots",
            "TRUNCATE restmemory_snapshots",
            "TRUNCATE restmemory_snapshots CASCADE",
            "DELETE FROM restmemory_control",
            "TRUNCATE restmemory_control",
        ] {
            let error = client.batch_execute(sql).expect_err(sql);
            let code = error.code().map(|code| code.code());
            assert_eq!(code, Some("23001"), "{sql}: {error:?}");
        }
        assert_eq!(database.stored(), before);
    };
    refuse_all(&mut client);
    // Only a superuser can try this.
    let replica = "SET session_replication_role = replica";
    if client.batch_execute(replica).is_ok() {
        refuse_all(&mut client);
    }
}

#[test]
fn the_tables_refuse_what_the_adapter_would_not_store() {
    let database = database!(
        migrated,
        "the_tables_refuse_what_the_adapter_would_not_store"
    );
    let memory = database.open();
    submit(&memory, &camera(1, "validated")).unwrap();
    memory.publish(&signer(), 1).unwrap();
    let before = database.stored();
    let mut client = database.connect();

    // The columns are taken from `columns`, so that they can differ from the envelope.
    let mut insert = |artifact: &Value, columns: &Value, hash: Option<&str>| {
        let text = artifact.to_string();
        let error = client.execute(
            "INSERT INTO restmemory_artifacts SELECT \
             coalesce($3, encode(sha256(convert_to($1, 'UTF8')), 'hex')), \
             c->>'game_slug', c->>'binary_sha256', c->>'module_name', c->>'arch', \
             c->>'artifact_role', c->>'artifact_key', (c->>'revision')::bigint, \
             (c->>'supersedes')::bigint, c->>'readiness', $1 \
             FROM (SELECT $2::text::jsonb AS c) AS columns",
            &[&text, &columns.to_string(), &hash],
        );
        let error = error.expect_err("it was stored");
        let constraint = error.as_db_error().and_then(|error| error.constraint());
        constraint.unwrap_or_else(|| panic!("{error:?}")).to_owned()
    };
    let taken = with(camera(1, "validated"), json!({"byte_size": 1}));
    let gap = camera(3, "validated");
    let unlinked = with(camera(2, "validated"), json!({"supersedes": null}));
    let skipping = with(camera(3, "validated"), json!({"supersedes": 1}));
    let first = keyed(1, 1);
    let retracted = with(first.clone(), json!({"readiness": "retracted"}));
    let role = with(first.clone(), json!({"artifact_role": "command"}));
    let bad_binary = with(first.clone(), json!({"binary_sha256": "A".repeat(64)}));
    for (artifact, expected) in [
        (&taken, "slot_revision"),
        (&gap, "predecessor"),
        (&unlinked, "supersedes"),
        (&skipping, "supersedes"),
        (&retracted, "first"),
        (&role, "role"),
        (&bad_binary, "binary"),
    ] {
        let expected = format!("restmemory_artifacts_{expected}");
        assert_eq!(insert(artifact, artifact, None), expected);
    }
    let hash = insert(&first, &first, Some(&"0".repeat(64)));
    assert_eq!(hash, "restmemory_artifacts_hash");
    for change in [
        json!({"game_slug": "other"}),
        json!({"binary_sha256": "b".repeat(64)}),
        json!({"module_name": "other.dll"}),
        json!({"arch": "x86"}),
        json!({"artifact_role": "visibility"}),
        json!({"artifact_key": "other"}),
        json!({"readiness": "stale"}),
    ] {
        let columns = with(first.clone(), change);
        let constraint = insert(&first, &columns, None);
        assert_eq!(constraint, "restmemory_artifacts_columns");
    }

    for (values, expected) in [
        ("1, NULL", "restmemory_snapshots_pkey"),
        ("2, NULL", "restmemory_snapshots_previous"),
        ("3, 1", "restmemory_snapshots_previous"),
        ("3, 2", "restmemory_snapshots_previous_sequence_fkey"),
    ] {
        let sql = format!(
            "INSERT INTO restmemory_snapshots (sequence, previous_sequence, manifest, signature) \
             VALUES ({values}, '', decode(repeat('00', 64), 'hex'))"
        );
        let error = client.batch_execute(&sql).unwrap_err();
        let constraint = error.as_db_error().and_then(|error| error.constraint());
        assert_eq!(constraint, Some(expected), "{error:?}");
    }
    let second = "INSERT INTO restmemory_control VALUES (false, false)";
    assert!(client.batch_execute(second).is_err());
    assert_eq!(database.stored(), before);
}

#[test]
fn simultaneous_writers_have_one_winner_per_revision() {
    const WRITERS: u64 = 8;
    const REVISIONS: u64 = 10;
    let database = database!(
        migrated,
        "simultaneous_writers_have_one_winner_per_revision"
    );
    let barrier = Barrier::new(WRITERS as usize);
    let of = |writer: u64, revision: u64| {
        let digest = format!("{writer:032x}{revision:032x}");
        let digest = json!({"evidence_digest": digest});
        seal(&with(camera(revision, "validated"), digest))
    };
    let wins: Vec<u64> = scope(|scope| {
        let writers: Vec<_> = (0..WRITERS)
            .map(|writer| {
                let (database, barrier) = (&database, &barrier);
                scope.spawn(move || {
                    let backend = database.backend();
                    let mut wins = 0;
                    for revision in 1..=REVISIONS {
                        let artifact = of(writer, revision);
                        barrier.wait();
                        match backend.append(&artifact).unwrap() {
                            Append::Stored => wins += 1,
                            Append::Conflict(head) => {
                                assert_eq!(head.unwrap().envelope().revision, revision);
                            }
                            Append::Paused => panic!("nothing was paused"),
                        }
                    }
                    wins
                })
            })
            .collect();
        writers.into_iter().map(|w| w.join().unwrap()).collect()
    });
    assert_eq!(wins.iter().sum::<u64>(), REVISIONS);
    let expected: Vec<u64> = (1..=REVISIONS).collect();
    assert_eq!(revisions(&database.open(), &of(0, 1).slot()), expected);
}

#[test]
fn a_pause_waits_for_writes_and_later_writes_wait_for_it() {
    let database = database!(
        migrated,
        "a_pause_waits_for_writes_and_later_writes_wait_for_it"
    );
    submit(&database.open(), &camera(1, "validated")).unwrap();
    let mut client = database.connect();
    // A submission that has passed its check but is not committed.
    let mut writing = client.transaction().unwrap();
    let lock = "SELECT publishing_paused FROM restmemory_control FOR SHARE";
    writing.query_one(lock, &[]).unwrap();
    scope(|scope| {
        // Another submission is not held up by it.
        let other = seal(&player(1, "validated"));
        assert_eq!(database.backend().append(&other).unwrap(), Append::Stored);

        let pause = scope.spawn(|| database.open().pause_publishing().unwrap());
        database.wait_for_blocked(1);
        // One that starts now cannot overtake the pause. Reading is not held up.
        let late = scope.spawn(|| {
            let artifact = seal(&camera(2, "validated"));
            database.backend().append(&artifact).unwrap()
        });
        database.wait_for_blocked(2);
        assert!(!database.open().is_publishing_paused().unwrap());
        assert_eq!(database.stored().version, 2);
        assert!(!pause.is_finished() && !late.is_finished());

        writing.commit().unwrap();
        pause.join().unwrap();
        assert_eq!(late.join().unwrap(), Append::Paused);
    });
    assert_eq!(database.stored().version, 2);
}

#[test]
fn a_write_that_waited_for_a_pause_stores_nothing() {
    let database = database!(migrated, "a_write_that_waited_for_a_pause_stores_nothing");
    let memory = database.open();
    submit(&memory, &camera(1, "validated")).unwrap();
    memory.publish(&signer(), 1).unwrap();
    type Write = fn(&RestMemory<PostgresBackend>) -> Result<(), Error>;
    let writes: [Write; 4] = [
        |memory| submit(memory, &camera(2, "validated")).map(drop),
        |memory| submit(memory, &camera(2, "retracted")).map(drop),
        |memory| memory.publish(&signer(), 2).map(drop),
        |memory| memory.rollback(&signer(), 1, 2).map(drop),
    ];
    let before = database.stored();
    for write in writes {
        let mut client = database.connect();
        // The flag still reads as not paused, so only the locking check can notice.
        let mut pausing = client.transaction().unwrap();
        let pause = "UPDATE restmemory_control SET publishing_paused = true";
        pausing.batch_execute(pause).unwrap();
        scope(|scope| {
            let write = scope.spawn(|| write(&database.open()));
            database.wait_for_blocked(1);
            pausing.commit().unwrap();
            assert_paused(write.join().unwrap());
        });
        assert_eq!(database.stored(), before);
        memory.resume_publishing().unwrap();
    }
}

#[test]
fn a_snapshot_never_misses_a_write_it_waited_for() {
    let database = database!(migrated, "a_snapshot_never_misses_a_write_it_waited_for");
    let memory = database.open();
    submit(&memory, &camera(1, "validated")).unwrap();
    let mut client = database.connect();
    let mut writing = client.transaction().unwrap();
    let lock = "SELECT publishing_paused FROM restmemory_control FOR SHARE";
    writing.query_one(lock, &[]).unwrap();
    scope(|scope| {
        let publish = scope.spawn(|| database.open().publish(&signer(), 1));
        database.wait_for_blocked(1);
        let retraction = seal(&camera(2, "retracted"));
        let sql = "INSERT INTO restmemory_artifacts SELECT $1, game_slug, binary_sha256, \
                   module_name, arch, artifact_role, artifact_key, 2, 1, 'retracted', $2 \
                   FROM restmemory_artifacts";
        let (hash, text) = (retraction.hash().to_string(), retraction.canonical_json());
        writing.execute(sql, &[&hash, &text]).unwrap();
        writing.commit().unwrap();
        let result = publish.join().unwrap();
        assert!(matches!(result, Err(Error::SnapshotConflict)), "{result:?}");
        let made = manifest(&memory.publish(&signer(), 1).unwrap());
        assert_eq!(made.snapshot_sequence, 1);
        assert!(made.artifacts.is_empty());
        assert_eq!(made.retractions, [retraction.hash()]);
    });
}

#[test]
fn nothing_is_stored_after_a_simultaneous_pause_returns() {
    const WRITERS: u64 = 4;
    let database = database!(
        migrated,
        "nothing_is_stored_after_a_simultaneous_pause_returns"
    );
    let mut successes = 0;
    let mut next = [1; WRITERS as usize];
    for _ in 0..5 {
        let barrier = Barrier::new(WRITERS as usize + 2);
        let at_pause = scope(|scope| {
            let mut writers = Vec::new();
            for (writer, first) in next.into_iter().enumerate() {
                let (database, barrier) = (&database, &barrier);
                writers.push(scope.spawn(move || {
                    let memory = database.open();
                    barrier.wait();
                    for revision in first.. {
                        match submit(&memory, &keyed(writer as u64, revision)) {
                            Ok(_) => {}
                            Err(Error::PublishingPaused) => return revision,
                            Err(error) => panic!("{error:?}"),
                        }
                    }
                    unreachable!()
                }));
            }
            let publisher = scope.spawn(|| {
                let memory = database.open();
                barrier.wait();
                let mut published = 0;
                loop {
                    match memory.publish(&signer(), 0) {
                        Ok(_) => published += 1,
                        Err(Error::SnapshotConflict) => {}
                        Err(Error::PublishingPaused) => return published,
                        Err(error) => panic!("{error:?}"),
                    }
                }
            });
            let admin = database.open();
            barrier.wait();
            sleep(Duration::from_millis(50));
            admin.pause_publishing().unwrap();
            let at_pause = database.stored();
            for (next, writer) in next.iter_mut().zip(writers) {
                let reached = writer.join().unwrap();
                successes += reached - *next;
                *next = reached;
            }
            successes += publisher.join().unwrap();
            at_pause
        });
        // What was reported as stored is stored, and all of it was before the pause returned.
        assert_eq!(database.stored(), at_pause);
        assert_eq!(at_pause.version, successes);
        database.open().resume_publishing().unwrap();
    }
    assert!(successes > 0);
    for (writer, next) in next.into_iter().enumerate() {
        let slot = seal(&keyed(writer as u64, 1)).slot();
        let expected: Vec<u64> = (1..next).collect();
        assert_eq!(revisions(&database.open(), &slot), expected);
    }
}
