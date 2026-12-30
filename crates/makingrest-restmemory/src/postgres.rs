//! Storage in PostgreSQL. The tables and their rules are in `migrations/`.
//!
//! Every write first locks the one row of `restmemory_control`, in the transaction that
//! stores. Submissions share that lock. A pause and a snapshot take it alone, so they wait for
//! the submissions that are under way, and later ones wait for them.
//!
//! Installations are apart from that. What one of them does locks its own row, so its requests
//! are admitted one after the other and those of others do not wait.
//!
//! An answer to a diagnostics request locks the row of that request.
//!
//! A heartbeat locks its installation and then the presence of that, and an end only the
//! latter. What is too old is deleted after that and without waiting, so that a transaction
//! that has locked the presence of others never waits for anything.

use crate::artifact::{ArtifactQuery, ArtifactSlot, ContentHash, SealedArtifact};
use crate::backend::{Append, AppendSnapshot, ArtifactBackend, BackendError, SnapshotSource};
use crate::diagnostics::{
    DiagnosticsBackend, DiagnosticsBundle, DiagnosticsRefusal, DiagnosticsRequest,
    DiagnosticsResponse, StoredRequest, deleted_until,
};
use crate::installation::{
    Admission, DAY, Denied, Installation, InstallationBackend, MINUTE, TokenHash, Usage,
};
use crate::presence::{
    PresenceBackend, PresenceRefusal, RunPresence, StoredPresence, presence_deleted_until,
    stale_until,
};
use crate::snapshot::SignedSnapshot;
use makingrest_bindb::restmemory::ArtifactEnvelope;
use postgres::types::ToSql;
use postgres::{Client, Config, GenericClient, IsolationLevel, NoTls, Row, Transaction};
use std::sync::{Mutex, MutexGuard, PoisonError};
use uuid::Uuid;

/// The version of a migration is its index plus 1.
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_artifact_ledger.sql"),
    include_str!("../migrations/0002_installations.sql"),
    include_str!("../migrations/0003_diagnostics.sql"),
    include_str!("../migrations/0004_presence.sql"),
];

/// Lets one process at a time migrate. The number only has to be the same everywhere.
const LOCK_MIGRATIONS: &str = "SELECT pg_advisory_xact_lock(7236542098113)";
const HAS_MIGRATIONS: &str = "SELECT to_regclass('restmemory_migrations') IS NOT NULL";
const CREATE_MIGRATIONS: &str = "CREATE TABLE IF NOT EXISTS restmemory_migrations \
     (version integer PRIMARY KEY, applied_at timestamptz NOT NULL DEFAULT now())";
const MIGRATED_VERSION: &str = "SELECT coalesce(max(version), 0) FROM restmemory_migrations";
const INSERT_MIGRATION: &str = "INSERT INTO restmemory_migrations (version) VALUES ($1)";

const PAUSED: &str = "SELECT publishing_paused FROM restmemory_control";
/// For a submission. After waiting for a pause it returns what that pause stored.
const PAUSED_FOR_SHARE: &str = "SELECT publishing_paused FROM restmemory_control FOR SHARE";
/// Comes before [`PAUSED_FOR_UPDATE`]. New `FOR SHARE` locks can overtake one that waits for
/// `FOR UPDATE`, so steady submissions could hold up a pause without end. Table locks queue,
/// and this one conflicts with that of `FOR SHARE` but not with plain reading.
const LOCK_CONTROL: &str = "LOCK TABLE restmemory_control IN EXCLUSIVE MODE";
const PAUSED_FOR_UPDATE: &str = "SELECT publishing_paused FROM restmemory_control FOR UPDATE";
const SET_PAUSED: &str = "UPDATE restmemory_control SET publishing_paused = $1";

const HISTORY: &str = "SELECT content_hash, envelope FROM restmemory_artifacts \
     WHERE game_slug = $1 AND binary_sha256 = $2 AND module_name = $3 AND arch = $4 \
     AND artifact_role = $5 AND artifact_key = $6 ORDER BY revision";
const HEAD: &str = "SELECT content_hash, envelope FROM restmemory_artifacts \
     WHERE game_slug = $1 AND binary_sha256 = $2 AND module_name = $3 AND arch = $4 \
     AND artifact_role = $5 AND artifact_key = $6 ORDER BY revision DESC LIMIT 1";
const HEADS: &str = "SELECT content_hash, envelope FROM restmemory_heads \
     WHERE binary_sha256 = $1 AND ($2::text IS NULL OR artifact_role = $2) \
     ORDER BY game_slug, binary_sha256, module_name, arch, artifact_role, artifact_key";
const ALL_HEADS: &str = "SELECT content_hash, envelope FROM restmemory_heads \
     ORDER BY game_slug, binary_sha256, module_name, arch, artifact_role, artifact_key";
const RETRACTIONS: &str = "SELECT content_hash, envelope FROM restmemory_current_retractions \
     ORDER BY game_slug, binary_sha256, module_name, arch, artifact_role, artifact_key";
const ARTIFACT: &str =
    "SELECT content_hash, envelope FROM restmemory_artifacts WHERE content_hash = $1";
/// Waits for a simultaneous insert of the same revision, and then stores nothing.
const INSERT_ARTIFACT: &str = "INSERT INTO restmemory_artifacts \
     (game_slug, binary_sha256, module_name, arch, artifact_role, artifact_key, \
     revision, supersedes, readiness, content_hash, envelope) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) ON CONFLICT DO NOTHING";

/// Rows are only ever added, so their number changes with each. The highest of some counter
/// would not do: transactions can commit in another order than they took their numbers in.
const VERSION: &str = "SELECT (SELECT count(*) FROM restmemory_artifacts) \
     + (SELECT count(*) FROM restmemory_snapshots)";
const LATEST_SEQUENCE: &str = "SELECT coalesce(max(sequence), 0) FROM restmemory_snapshots";
const SNAPSHOT: &str = "SELECT manifest, signature FROM restmemory_snapshots WHERE sequence = $1";
const LATEST_SNAPSHOT: &str =
    "SELECT manifest, signature FROM restmemory_snapshots ORDER BY sequence DESC LIMIT 1";
const INSERT_SNAPSHOT: &str = "INSERT INTO restmemory_snapshots \
     (sequence, previous_sequence, manifest, signature) \
     VALUES ($1::bigint, nullif($1::bigint - 1, 0), $2, $3)";

const INSERT_INSTALLATION: &str =
    "INSERT INTO restmemory_installations (installation_id, token_hash) VALUES ($1, $2)";
const REVOKE: &str =
    "UPDATE restmemory_installations SET revoked = true WHERE installation_id = $1";
const INSTALLATION: &str =
    "SELECT token_hash, revoked FROM restmemory_installations WHERE installation_id = $1";
/// After waiting for a revocation it returns that.
const INSTALLATION_FOR_UPDATE: &str = "SELECT token_hash, revoked FROM restmemory_installations \
     WHERE installation_id = $1 FOR UPDATE";
const USAGE: &str = "SELECT coalesce(bool_or(nonce = $2), false), \
     count(*) FILTER (WHERE admitted_at > $3), count(*) FILTER (WHERE admitted_at > $4) \
     FROM restmemory_admissions WHERE installation_id = $1";
const DELETE_EXPIRED: &str =
    "DELETE FROM restmemory_admissions WHERE installation_id = $1 AND admitted_at <= $2";
const INSERT_ADMISSION: &str = "INSERT INTO restmemory_admissions \
     (installation_id, nonce, admitted_at) VALUES ($1, $2, $3)";

/// Leaves out rows that are locked, because another call is deleting them. So two calls never
/// wait for each other here, and what they read after it has to be checked for its age.
const DELETE_OLD_DIAGNOSTICS: &str = "DELETE FROM restmemory_diagnostics WHERE request_id IN \
     (SELECT request_id FROM restmemory_diagnostics \
     WHERE coalesce(responded_at, expires_at) <= $1 FOR UPDATE SKIP LOCKED)";
const INSERT_DIAGNOSTICS: &str = "INSERT INTO restmemory_diagnostics \
     (request_id, installation_id, run_hash, created_at, expires_at) VALUES ($1, $2, $3, $4, $5)";
const PENDING_DIAGNOSTICS: &str = "SELECT request_id, installation_id, run_hash, created_at, \
     expires_at, responded_at FROM restmemory_diagnostics \
     WHERE installation_id = $1 AND responded_at IS NULL AND expires_at > $2 \
     ORDER BY created_at, request_id";
/// After waiting for another answer it returns that.
const DIAGNOSTICS_FOR_UPDATE: &str = "SELECT request_id, installation_id, run_hash, created_at, \
     expires_at, responded_at FROM restmemory_diagnostics WHERE request_id = $1 FOR UPDATE";
const DIAGNOSTICS_RESPONSE: &str = "SELECT request_id, installation_id, run_hash, created_at, \
     expires_at, responded_at, bundle, bundle_sha256 FROM restmemory_diagnostics \
     WHERE request_id = $1";
const RESPOND: &str = "UPDATE restmemory_diagnostics \
     SET responded_at = $2, bundle = $3, bundle_sha256 = $4 WHERE request_id = $1";

/// Leaves out rows that are locked, because another call is deleting or renewing them.
const DELETE_OLD_PRESENCE: &str = "DELETE FROM restmemory_presence WHERE installation_id IN \
     (SELECT installation_id FROM restmemory_presence \
     WHERE coalesce(ended_at, last_seen) <= $1 FOR UPDATE SKIP LOCKED)";
const PRESENCE_FOR_UPDATE: &str = "SELECT installation_id, run_hash, last_seen, ended_at \
     FROM restmemory_presence WHERE installation_id = $1 FOR UPDATE";
const UPSERT_PRESENCE: &str = "INSERT INTO restmemory_presence \
     (installation_id, run_hash, last_seen) VALUES ($1, $2, $3) \
     ON CONFLICT (installation_id) DO UPDATE \
     SET run_hash = excluded.run_hash, last_seen = excluded.last_seen, ended_at = NULL";
const END_RUN: &str = "UPDATE restmemory_presence SET ended_at = coalesce(ended_at, $2) \
     WHERE installation_id = $1";
const ACTIVE_RUNS: &str = "SELECT installation_id, run_hash, last_seen, ended_at \
     FROM restmemory_presence JOIN restmemory_installations USING (installation_id) \
     WHERE ended_at IS NULL AND last_seen > $1 AND NOT revoked \
     ORDER BY last_seen DESC, installation_id";

impl From<postgres::Error> for BackendError {
    fn from(error: postgres::Error) -> Self {
        Self(Box::new(error))
    }
}

fn corrupt(what: &'static str) -> BackendError {
    BackendError(what.into())
}

/// Keeps everything in PostgreSQL.
///
/// It has one connection, which its calls take in turn; open several for more. When it is lost,
/// the call that notices fails. After that a backend from [`Self::connect`] connects again, and
/// every call on one from [`Self::new`] fails. If it is lost during a write, that write may
/// still have been stored: submitting the artifact again then is a conflict whose head is that
/// artifact, and a pause can simply be repeated.
///
/// The calls block, and must not be made on a thread that runs async tasks.
pub struct PostgresBackend {
    client: Mutex<Client>,
    /// How to connect again.
    config: Option<Config>,
}

impl PostgresBackend {
    /// `client` needs a database that [`Self::migrate`] was run on. How it connects, and
    /// whether with TLS, is up to the caller.
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
            config: None,
        }
    }

    /// Connects without TLS, so only over a network that is trusted. It changes no tables, and
    /// every connection it makes fails unless they are exactly of the version of this program.
    pub fn connect(config: Config) -> Result<Self, BackendError> {
        Ok(Self {
            client: Mutex::new(connect_migrated(&config)?),
            config: Some(config),
        })
    }

    /// Creates or updates the tables, all or nothing. The role has to own them. It fails when
    /// they are from a newer version than this.
    pub fn migrate(client: &mut Client) -> Result<(), BackendError> {
        let mut tx = begin_write(client)?;
        tx.batch_execute(LOCK_MIGRATIONS)?;
        tx.batch_execute(CREATE_MIGRATIONS)?;
        let applied: i32 = tx.query_one(MIGRATED_VERSION, &[])?.try_get(0)?;
        let applied = usize::try_from(applied).ok();
        let pending = applied.and_then(|applied| Some((applied, MIGRATIONS.get(applied..)?)));
        let (applied, pending) = pending.ok_or(corrupt("unknown database version"))?;
        for (version, migration) in (applied as i32 + 1..).zip(pending) {
            tx.batch_execute(migration)?;
            tx.execute(INSERT_MIGRATION, &[&version])?;
        }
        Ok(tx.commit()?)
    }

    // A transaction that a panic leaves behind is rolled back, so the connection is still good.
    fn client(&self) -> Result<MutexGuard<'_, Client>, BackendError> {
        let mut client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(config) = self.config.as_ref().filter(|_| client.is_closed()) {
            *client = connect_migrated(config)?;
        }
        Ok(client)
    }

    /// Runs `operation` after deleting what is too old, in one transaction. A refusal is a
    /// result like any other, so the deletion is committed with it.
    fn diagnostics<T>(
        &self,
        now: i64,
        operation: impl FnOnce(&mut Transaction<'_>) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        let mut client = self.client()?;
        let mut tx = begin_write(&mut client)?;
        tx.execute(DELETE_OLD_DIAGNOSTICS, &[&deleted_until(now)])?;
        let result = operation(&mut tx)?;
        tx.commit()?;
        Ok(result)
    }

    /// Like [`Self::diagnostics`], but the deletion comes last. It locks rows of other
    /// installations, and `operation` can wait, so the other order could deadlock.
    fn presence<T>(
        &self,
        now: i64,
        operation: impl FnOnce(&mut Transaction<'_>) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        let mut client = self.client()?;
        let mut tx = begin_write(&mut client)?;
        let result = operation(&mut tx)?;
        tx.execute(DELETE_OLD_PRESENCE, &[&presence_deleted_until(now)])?;
        tx.commit()?;
        Ok(result)
    }
}

/// This only reads, so a role without the right to change the tables can do it.
fn connect_migrated(config: &Config) -> Result<Client, BackendError> {
    let mut client = config.connect(NoTls)?;
    if !client.query_one(HAS_MIGRATIONS, &[])?.try_get(0)? {
        return Err(corrupt("the database was not migrated"));
    }
    let applied: i32 = client.query_one(MIGRATED_VERSION, &[])?.try_get(0)?;
    match usize::try_from(applied) {
        Ok(applied) if applied == MIGRATIONS.len() => Ok(client),
        Ok(applied) if applied < MIGRATIONS.len() => {
            Err(corrupt("the database needs a migration to this version"))
        }
        _ => Err(corrupt("unknown database version")),
    }
}

/// Each statement has to see what was committed while it waited for the lock before it, so
/// this does not depend on the default isolation of the database.
fn begin_write(client: &mut Client) -> Result<Transaction<'_>, BackendError> {
    let builder = client.build_transaction();
    let builder = builder.isolation_level(IsolationLevel::ReadCommitted);
    Ok(builder.read_only(false).start()?)
}

/// Without its row this is an error, so that a broken database does not count as not paused.
fn paused(client: &mut impl GenericClient, sql: &str) -> Result<bool, BackendError> {
    Ok(client.query_one(sql, &[])?.try_get(0)?)
}

fn paused_alone(tx: &mut Transaction<'_>) -> Result<bool, BackendError> {
    tx.batch_execute(LOCK_CONTROL)?;
    paused(tx, PAUSED_FOR_UPDATE)
}

fn number(client: &mut impl GenericClient, sql: &str) -> Result<u64, BackendError> {
    let number: i64 = client.query_one(sql, &[])?.try_get(0)?;
    u64::try_from(number).map_err(|_| corrupt("stored number is negative"))
}

fn installation(
    client: &mut impl GenericClient,
    sql: &str,
    id: Uuid,
) -> Result<Option<Installation>, BackendError> {
    let read = |row: Row| {
        let hash: &[u8] = row.try_get("token_hash")?;
        let hash = hash.try_into();
        let hash = hash.map_err(|_| corrupt("stored token hash has a wrong size"))?;
        Ok(Installation {
            token_hash: TokenHash::from_bytes(hash),
            revoked: row.try_get("revoked")?,
        })
    };
    client.query_opt(sql, &[&id])?.map(read).transpose()
}

fn stored_request(row: &Row) -> Result<StoredRequest, BackendError> {
    let run_hash: Option<&[u8]> = row.try_get("run_hash")?;
    let run_hash = run_hash.map(|hash| hash.try_into()).transpose();
    Ok(StoredRequest {
        request: DiagnosticsRequest {
            request_id: row.try_get("request_id")?,
            installation_id: row.try_get("installation_id")?,
            run_hash: run_hash.map_err(|_| corrupt("stored run hash has a wrong size"))?,
            created_at: row.try_get("created_at")?,
            expires_at: row.try_get("expires_at")?,
        },
        responded_at: row.try_get("responded_at")?,
    })
}

fn stored_presence(row: &Row) -> Result<StoredPresence, BackendError> {
    let run_hash: &[u8] = row.try_get("run_hash")?;
    let run_hash = run_hash.try_into();
    Ok(StoredPresence {
        presence: RunPresence {
            installation_id: row.try_get("installation_id")?,
            run_hash: run_hash.map_err(|_| corrupt("stored run hash has a wrong size"))?,
            last_seen: row.try_get("last_seen")?,
        },
        ended_at: row.try_get("ended_at")?,
    })
}

fn snapshot(row: Row) -> Result<SignedSnapshot, BackendError> {
    let signature: &[u8] = row.try_get("signature")?;
    let signature = signature.try_into();
    Ok(SignedSnapshot {
        manifest: row.try_get("manifest")?,
        signature: signature.map_err(|_| corrupt("stored signature has a wrong size"))?,
    })
}

/// Stored artifacts are validated like any other, and have to be what their hash says.
fn artifact(row: &Row) -> Result<SealedArtifact, BackendError> {
    let envelope = ArtifactEnvelope::from_json(row.try_get("envelope")?);
    let sealed = envelope.and_then(SealedArtifact::seal);
    let sealed = sealed.map_err(|error| BackendError(Box::new(error)))?;
    if ContentHash::parse(row.try_get("content_hash")?) != Some(sealed.hash()) {
        return Err(corrupt("stored artifact does not match its hash"));
    }
    Ok(sealed)
}

fn artifacts(
    client: &mut impl GenericClient,
    sql: &str,
    params: &[&(dyn ToSql + Sync)],
) -> Result<Vec<SealedArtifact>, BackendError> {
    client.query(sql, params)?.iter().map(artifact).collect()
}

fn of_slot(
    client: &mut impl GenericClient,
    sql: &str,
    slot: &ArtifactSlot,
) -> Result<Vec<SealedArtifact>, BackendError> {
    let [game, binary, module, arch, role, key] = slot.parts();
    artifacts(client, sql, &[&game, &binary, &module, &arch, &role, &key])
}

impl ArtifactBackend for PostgresBackend {
    fn history(&self, slot: &ArtifactSlot) -> Result<Vec<SealedArtifact>, BackendError> {
        of_slot(&mut *self.client()?, HISTORY, slot)
    }

    fn heads(&self, query: &ArtifactQuery) -> Result<Vec<SealedArtifact>, BackendError> {
        let role = query.role().map(|role| role.as_str());
        let params: [&(dyn ToSql + Sync); 2] = [&query.binary_sha256(), &role];
        artifacts(&mut *self.client()?, HEADS, &params)
    }

    fn artifact(&self, hash: &ContentHash) -> Result<Option<SealedArtifact>, BackendError> {
        let found = artifacts(&mut *self.client()?, ARTIFACT, &[&hash.to_string()]);
        Ok(found?.pop())
    }

    fn append(&self, artifact: &SealedArtifact) -> Result<Append, BackendError> {
        let mut client = self.client()?;
        let mut tx = begin_write(&mut client)?;
        if paused(&mut tx, PAUSED_FOR_SHARE)? {
            return Ok(Append::Paused);
        }
        let slot = artifact.slot();
        let current = of_slot(&mut tx, HEAD, &slot)?.pop();
        let revision = current.as_ref().map_or(0, |head| head.envelope().revision);
        if artifact.envelope().revision.checked_sub(1) != Some(revision) {
            return Ok(Append::Conflict(current.map(Box::new)));
        }
        let signed = |n: u64| i64::try_from(n).map_err(|_| corrupt("revision is too high"));
        let [game, binary, module, arch, role, key] = slot.parts();
        let stored = tx.execute(
            INSERT_ARTIFACT,
            &[
                &game,
                &binary,
                &module,
                &arch,
                &role,
                &key,
                &signed(artifact.envelope().revision)?,
                &artifact.envelope().supersedes.map(signed).transpose()?,
                &artifact.envelope().readiness.as_str(),
                &artifact.hash().to_string(),
                &artifact.canonical_json(),
            ],
        )?;
        if stored == 0 {
            // Another submission of this revision was first, and is committed by now.
            let head = of_slot(&mut tx, HEAD, &slot)?.pop();
            return Ok(Append::Conflict(head.map(Box::new)));
        }
        tx.commit()?;
        Ok(Append::Stored)
    }

    fn snapshot_source(&self) -> Result<SnapshotSource, BackendError> {
        let mut client = self.client()?;
        // All statements see the same moment.
        let builder = client.build_transaction().read_only(true);
        let mut tx = builder
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()?;
        let source = SnapshotSource {
            version: number(&mut tx, VERSION)?,
            latest_sequence: number(&mut tx, LATEST_SEQUENCE)?,
            heads: artifacts(&mut tx, ALL_HEADS, &[])?,
            retractions: artifacts(&mut tx, RETRACTIONS, &[])?,
        };
        tx.commit()?;
        Ok(source)
    }

    fn snapshot(&self, sequence: u64) -> Result<Option<SignedSnapshot>, BackendError> {
        let Ok(sequence) = i64::try_from(sequence) else {
            return Ok(None);
        };
        let row = self.client()?.query_opt(SNAPSHOT, &[&sequence])?;
        row.map(snapshot).transpose()
    }

    fn latest_snapshot(&self) -> Result<Option<SignedSnapshot>, BackendError> {
        let row = self.client()?.query_opt(LATEST_SNAPSHOT, &[])?;
        row.map(snapshot).transpose()
    }

    fn append_snapshot(
        &self,
        snapshot: &SignedSnapshot,
        sequence: u64,
        version: u64,
    ) -> Result<AppendSnapshot, BackendError> {
        let mut client = self.client()?;
        let mut tx = begin_write(&mut client)?;
        if paused_alone(&mut tx)? {
            return Ok(AppendSnapshot::Paused);
        }
        // Nothing else can be stored until this commits, so what is read here stays true.
        let next = number(&mut tx, LATEST_SEQUENCE)? + 1;
        if number(&mut tx, VERSION)? != version || sequence != next {
            return Ok(AppendSnapshot::Conflict);
        }
        let sequence = i64::try_from(sequence).map_err(|_| corrupt("sequence is too high"))?;
        let signature = snapshot.signature.as_slice();
        tx.execute(
            INSERT_SNAPSHOT,
            &[&sequence, &snapshot.manifest, &signature],
        )?;
        tx.commit()?;
        Ok(AppendSnapshot::Stored)
    }

    fn publishing_paused(&self) -> Result<bool, BackendError> {
        paused(&mut *self.client()?, PAUSED)
    }

    fn set_publishing_paused(&self, paused: bool) -> Result<(), BackendError> {
        let mut client = self.client()?;
        let mut tx = begin_write(&mut client)?;
        paused_alone(&mut tx)?;
        tx.execute(SET_PAUSED, &[&paused])?;
        Ok(tx.commit()?)
    }
}

impl InstallationBackend for PostgresBackend {
    fn enrol(&self, installation_id: Uuid, token_hash: &TokenHash) -> Result<(), BackendError> {
        let hash = token_hash.as_bytes().as_slice();
        self.client()?
            .execute(INSERT_INSTALLATION, &[&installation_id, &hash])?;
        Ok(())
    }

    fn revoke(&self, installation_id: Uuid) -> Result<bool, BackendError> {
        let mut client = self.client()?;
        let mut tx = begin_write(&mut client)?;
        let found = tx.execute(REVOKE, &[&installation_id])? != 0;
        tx.commit()?;
        Ok(found)
    }

    fn authenticate(
        &self,
        installation_id: Uuid,
        token_hash: &TokenHash,
    ) -> Result<Result<(), Denied>, BackendError> {
        let stored = installation(&mut *self.client()?, INSTALLATION, installation_id)?;
        Ok(token_hash.authenticate(stored.as_ref()))
    }

    fn admit(&self, admission: &Admission) -> Result<Result<(), Denied>, BackendError> {
        let id = admission.installation_id;
        let mut client = self.client()?;
        let mut tx = begin_write(&mut client)?;
        // Once without a lock, so that wrong tokens cannot hold up the installation, and once
        // with it, because it can have been revoked in between.
        for sql in [INSTALLATION, INSTALLATION_FOR_UPDATE] {
            let stored = installation(&mut tx, sql, id)?;
            if let Err(denied) = admission.token_hash.authenticate(stored.as_ref()) {
                return Ok(Err(denied));
            }
        }
        let nonce = admission.nonce.as_slice();
        let minute = admission.now.saturating_sub(MINUTE);
        let day = admission.now.saturating_sub(DAY);
        let row = tx.query_one(USAGE, &[&id, &nonce, &minute, &day])?;
        let count = |index: usize| -> Result<u64, BackendError> {
            let count: i64 = row.try_get(index)?;
            u64::try_from(count).map_err(|_| corrupt("a count is negative"))
        };
        let usage = Usage {
            nonce_used: row.try_get(0)?,
            last_minute: count(1)?,
            last_day: count(2)?,
        };
        if let Err(denied) = admission.check_usage(&usage) {
            return Ok(Err(denied));
        }
        tx.execute(DELETE_EXPIRED, &[&id, &day])?;
        tx.execute(INSERT_ADMISSION, &[&id, &nonce, &admission.now])?;
        tx.commit()?;
        Ok(Ok(()))
    }
}

impl DiagnosticsBackend for PostgresBackend {
    fn create_diagnostics(
        &self,
        request: &DiagnosticsRequest,
    ) -> Result<Result<(), DiagnosticsRefusal>, BackendError> {
        self.diagnostics(request.created_at, |tx| {
            // The lock makes this wait for a revocation that is under way.
            let found = installation(tx, INSTALLATION_FOR_UPDATE, request.installation_id)?;
            if found.is_none_or(|installation| installation.revoked) {
                return Ok(Err(DiagnosticsRefusal::InstallationNotFound));
            }
            let run_hash = request.run_hash.as_ref().map(|hash| hash.as_slice());
            tx.execute(
                INSERT_DIAGNOSTICS,
                &[
                    &request.request_id,
                    &request.installation_id,
                    &run_hash,
                    &request.created_at,
                    &request.expires_at,
                ],
            )?;
            Ok(Ok(()))
        })
    }

    fn pending_diagnostics(
        &self,
        installation_id: Uuid,
        now: i64,
    ) -> Result<Vec<DiagnosticsRequest>, BackendError> {
        self.diagnostics(now, |tx| {
            let rows = tx.query(PENDING_DIAGNOSTICS, &[&installation_id, &now])?;
            let request = |row| Ok(stored_request(row)?.request);
            rows.iter().map(request).collect()
        })
    }

    fn respond_diagnostics(
        &self,
        installation_id: Uuid,
        request_id: Uuid,
        bundle: &DiagnosticsBundle,
        now: i64,
    ) -> Result<Result<(), DiagnosticsRefusal>, BackendError> {
        self.diagnostics(now, |tx| {
            let row = tx.query_opt(DIAGNOSTICS_FOR_UPDATE, &[&request_id])?;
            let stored = row.as_ref().map(stored_request).transpose()?;
            let checked = StoredRequest::check_respond(stored.as_ref(), installation_id, now);
            if checked.is_ok() {
                let hash = bundle.sha256().as_slice();
                tx.execute(RESPOND, &[&request_id, &now, &bundle.bytes(), &hash])?;
            }
            Ok(checked)
        })
    }

    fn diagnostics_response(
        &self,
        request_id: Uuid,
        now: i64,
    ) -> Result<Result<DiagnosticsResponse, DiagnosticsRefusal>, BackendError> {
        self.diagnostics(now, |tx| {
            let row = tx.query_opt(DIAGNOSTICS_RESPONSE, &[&request_id])?;
            let stored = row.as_ref().map(stored_request).transpose()?;
            let responded_at = match StoredRequest::check_fetch(stored.as_ref(), now) {
                Ok(responded_at) => responded_at,
                Err(refusal) => return Ok(Err(refusal)),
            };
            let (Some(row), Some(stored)) = (row, stored) else {
                return Ok(Err(DiagnosticsRefusal::RequestNotFound));
            };
            let hash: &[u8] = row.try_get("bundle_sha256")?;
            let bundle = hash.try_into().ok().map(|hash| {
                let bytes = row.try_get("bundle")?;
                Ok::<_, BackendError>(DiagnosticsBundle::new(bytes, hash).ok())
            });
            let bundle = bundle.transpose()?.flatten();
            Ok(Ok(DiagnosticsResponse {
                request: stored.request,
                responded_at,
                bundle: bundle.ok_or(corrupt("stored bundle does not match its hash"))?,
            }))
        })
    }
}

impl PresenceBackend for PostgresBackend {
    fn heartbeat(
        &self,
        presence: &RunPresence,
    ) -> Result<Result<(), PresenceRefusal>, BackendError> {
        let (id, now) = (presence.installation_id, presence.last_seen);
        self.presence(now, |tx| {
            // The lock makes this wait for a revocation that is under way, and heartbeats of
            // one installation for each other, also when nothing is stored for it yet.
            let found = installation(tx, INSTALLATION_FOR_UPDATE, id)?;
            if found.is_none_or(|installation| installation.revoked) {
                return Ok(Err(PresenceRefusal::InstallationNotFound));
            }
            let row = tx.query_opt(PRESENCE_FOR_UPDATE, &[&id])?;
            let stored = row.as_ref().map(stored_presence).transpose()?;
            let checked = StoredPresence::check_heartbeat(stored.as_ref(), &presence.run_hash, now);
            if checked.is_ok() {
                tx.execute(UPSERT_PRESENCE, &[&id, &presence.run_hash.as_slice(), &now])?;
            }
            Ok(checked)
        })
    }

    fn end_run(
        &self,
        installation_id: Uuid,
        run_hash: &[u8; 32],
        now: i64,
    ) -> Result<Result<(), PresenceRefusal>, BackendError> {
        self.presence(now, |tx| {
            let row = tx.query_opt(PRESENCE_FOR_UPDATE, &[&installation_id])?;
            let stored = row.as_ref().map(stored_presence).transpose()?;
            let checked = StoredPresence::check_end(stored.as_ref(), run_hash, now);
            if checked.is_ok() {
                tx.execute(END_RUN, &[&installation_id, &now])?;
            }
            Ok(checked)
        })
    }

    fn active_runs(&self, now: i64) -> Result<Vec<RunPresence>, BackendError> {
        self.presence(now, |tx| {
            let rows = tx.query(ACTIVE_RUNS, &[&stale_until(now)])?;
            let presence = |row| Ok(stored_presence(row)?.presence);
            rows.iter().map(presence).collect()
        })
    }
}

/// These need no database. What the statements do is tested in `tests/postgres.rs`.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::{MAX_DIAGNOSTICS_BYTES, MAX_DIAGNOSTICS_TTL};
    use makingrest_bindb::restmemory::{ArtifactRole, MAX_ARTIFACT_BYTES, Readiness};

    /// The migrations without comments and with single spaces.
    fn schema() -> String {
        let lines = MIGRATIONS.iter().flat_map(|sql| sql.lines());
        let code = lines.map(|line| line.split("--").next().unwrap());
        let code: Vec<_> = code.flat_map(str::split_whitespace).collect();
        code.join(" ")
    }

    /// The quoted values of `column IN (...)`.
    fn listed(column: &str) -> Vec<String> {
        let schema = schema();
        let (_, list) = schema.split_once(&format!("{column} IN (")).unwrap();
        let (list, _) = list.split_once(')').unwrap();
        let values = list.split(',').map(|value| value.trim().trim_matches('\''));
        values.map(str::to_string).collect()
    }

    #[test]
    fn the_schema_has_the_values_of_the_contract() {
        let roles: Vec<_> = ArtifactRole::ALL.iter().map(|r| r.as_str()).collect();
        assert_eq!(listed("artifact_role"), roles);
        let readiness: Vec<_> = Readiness::ALL.iter().map(|r| r.as_str()).collect();
        assert_eq!(listed("readiness"), readiness);
        let size = format!("octet_length(envelope) <= {MAX_ARTIFACT_BYTES}");
        assert!(schema().contains(&size));
    }

    #[test]
    fn the_schema_has_the_limits_of_diagnostics() {
        let size = format!("octet_length(bundle) BETWEEN 1 AND {MAX_DIAGNOSTICS_BYTES}");
        let ttl = format!("expires_at - created_at <= {MAX_DIAGNOSTICS_TTL}");
        assert!(schema().contains(&size) && schema().contains(&ttl));
    }

    #[test]
    fn histories_are_protected_and_never_changed() {
        let schema = schema();
        for table in ["restmemory_artifacts", "restmemory_snapshots"] {
            for expected in [
                format!(
                    "BEFORE UPDATE OR DELETE OR TRUNCATE ON {table} FOR EACH STATEMENT \
                     EXECUTE FUNCTION restmemory_reject_change()"
                ),
                format!("ALTER TABLE {table} ENABLE ALWAYS TRIGGER restmemory_append_only"),
            ] {
                assert!(schema.contains(&expected), "{expected}");
            }
        }
        let writes = [INSERT_ARTIFACT, INSERT_SNAPSHOT, INSERT_MIGRATION];
        assert!(writes.iter().all(|sql| !sql.contains("DO UPDATE")));
        assert!(SET_PAUSED.starts_with("UPDATE restmemory_control "));
    }

    #[test]
    fn writes_lock_the_pause_and_reads_do_not() {
        assert!(PAUSED_FOR_SHARE.ends_with(" FOR SHARE"));
        assert!(PAUSED_FOR_UPDATE.ends_with(" FOR UPDATE"));
        for sql in [
            PAUSED,
            HISTORY,
            HEAD,
            HEADS,
            ALL_HEADS,
            RETRACTIONS,
            ARTIFACT,
            VERSION,
            LATEST_SEQUENCE,
            SNAPSHOT,
            LATEST_SNAPSHOT,
        ] {
            assert!(
                sql.starts_with("SELECT ") && !sql.contains(" FOR "),
                "{sql}"
            );
        }
        // Current revisions are chosen before anyone looks at their readiness.
        assert!(!HEADS.contains("readiness") && !HEAD.contains("readiness"));
    }
}
