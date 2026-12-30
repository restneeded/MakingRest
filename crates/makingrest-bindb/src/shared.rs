//! The local cache of one shared RestMemory snapshot.
//!
//! The caller has already checked where the snapshot is from: this only keeps it, so that it
//! can be used again without a connection. Artifacts stay untrusted data, so every envelope is
//! validated when it is written and again when it is read. No failure repeats text of one.

use crate::facts::db_err;
use crate::restmemory::{ArtifactEnvelope, ArtifactRole, Readiness, RestMemoryError, is_sha256};
use makingrest_wbcore::TypedFailure;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use std::collections::{BTreeSet, HashSet};

const SEQUENCE_KEY: &str = "shared_snapshot_sequence";
const CORRUPT: &str = "SharedCacheCorrupt";

/// The envelopes of the snapshot, as they were given.
const SNAPSHOT: &str = "shared_artifacts";
/// The latest retraction ever seen of each slot, also when later snapshots leave it out.
const RETRACTIONS: &str = "shared_retractions";

const SLOT: &str = "binary_sha256, artifact_role, artifact_key, game_slug, module_name, arch";

/// The values of [`SLOT`].
fn slot(artifact: &ArtifactEnvelope) -> [&str; 6] {
    [
        &artifact.binary_sha256,
        artifact.artifact_role.as_str(),
        &artifact.artifact_key,
        &artifact.game_slug,
        &artifact.module_name,
        &artifact.arch,
    ]
}

fn is_retraction(artifact: &ArtifactEnvelope) -> bool {
    artifact.readiness == Readiness::Retracted
}

fn invalid(message: String) -> TypedFailure {
    TypedFailure::new(
        "SharedSnapshotInvalid",
        message,
        "fetch the snapshot again; the cached one was not changed",
    )
}

fn corrupt(what: &str) -> TypedFailure {
    TypedFailure::new(
        CORRUPT,
        format!("the shared artifact cache has {what}"),
        "fetch the current snapshot again to replace the cache",
    )
}

/// Makes several reads see one state. It is `None` when a transaction already does.
pub(crate) fn read_transaction(conn: &Connection) -> Result<Option<Transaction<'_>>, TypedFailure> {
    conn.is_autocommit()
        .then(|| conn.unchecked_transaction())
        .transpose()
        .map_err(db_err("begin shared read"))
}

/// Whether the DB has the tables of the cache. One opened for reading only can be older.
fn has_cache(conn: &Connection) -> Result<bool, TypedFailure> {
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN (?1, ?2)",
            [SNAPSHOT, RETRACTIONS],
            |r| r.get(0),
        )
        .map_err(db_err("find shared cache"))?;
    Ok(tables == 2)
}

/// 0 when there is no snapshot.
fn sequence(conn: &Connection) -> Result<u64, TypedFailure> {
    let text: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [SEQUENCE_KEY],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err("read shared sequence"))?;
    text.map_or(Ok(0), |text| {
        text.parse().map_err(|_| corrupt("an invalid sequence"))
    })
}

/// Reads the envelopes in `table`, all or those of one binary and role, in slot order.
fn read(
    conn: &Connection,
    table: &str,
    binary_sha256: Option<&str>,
    role: Option<ArtifactRole>,
) -> Result<Vec<ArtifactEnvelope>, TypedFailure> {
    let mut sql = format!("SELECT envelope, {SLOT} FROM {table} WHERE 1");
    let mut values = Vec::new();
    for (column, value) in [
        ("binary_sha256", binary_sha256),
        ("artifact_role", role.map(ArtifactRole::as_str)),
    ] {
        if let Some(value) = value {
            values.push(value);
            sql.push_str(&format!(" AND {column} = ?{}", values.len()));
        }
    }
    sql.push_str(&format!(" ORDER BY {SLOT}, envelope"));
    let mut stmt = conn.prepare(&sql).map_err(db_err("prepare shared read"))?;
    let rows = stmt
        .query_map(params_from_iter(values), |r| {
            let mut columns = Vec::with_capacity(6);
            for column in 1..=6 {
                columns.push(r.get::<_, String>(column)?);
            }
            Ok((r.get::<_, String>(0)?, columns))
        })
        .map_err(db_err("query shared artifacts"))?;
    let mut out = Vec::new();
    for row in rows {
        let (text, columns) = row.map_err(db_err("read shared artifact"))?;
        let artifact = ArtifactEnvelope::from_json(&text)
            .map_err(|e| corrupt(&format!("an invalid artifact: {e}")))?;
        if slot(&artifact)[..] != columns[..] {
            return Err(corrupt("an artifact in the slot of another"));
        }
        out.push(artifact);
    }
    Ok(out)
}

pub(crate) fn load(conn: &Connection) -> Result<(u64, Vec<ArtifactEnvelope>), TypedFailure> {
    let _tx = read_transaction(conn)?;
    if !has_cache(conn)? {
        return Ok((0, Vec::new()));
    }
    Ok((sequence(conn)?, read(conn, SNAPSHOT, None, None)?))
}

pub(crate) fn artifacts(
    conn: &Connection,
    binary_sha256: &str,
    role: Option<ArtifactRole>,
) -> Result<Vec<ArtifactEnvelope>, TypedFailure> {
    // An error, so that it does not look like a binary nothing is known of.
    if !is_sha256(binary_sha256) {
        return Err(TypedFailure::invalid_argument(
            "the binary is not a lowercase SHA-256",
            "pass the 64 lowercase hex characters of the binary's SHA-256",
        ));
    }
    let _tx = read_transaction(conn)?;
    match has_cache(conn)? {
        true => read(conn, SNAPSHOT, Some(binary_sha256), role),
        false => Ok(Vec::new()),
    }
}

/// What currently stands for each slot of the binary: its artifact, or its retraction when no
/// newer revision than that is in the snapshot.
pub(crate) fn heads(
    conn: &Connection,
    binary_sha256: &str,
    role: Option<ArtifactRole>,
) -> Result<Vec<ArtifactEnvelope>, TypedFailure> {
    let _tx = read_transaction(conn)?;
    let mut heads = artifacts(conn, binary_sha256, role)?;
    if !has_cache(conn)? {
        return Ok(heads);
    }
    let mut retractions = read(conn, RETRACTIONS, Some(binary_sha256), role)?;
    heads.retain(|a| {
        let retracted = |r: &ArtifactEnvelope| r.same_slot(a) && a.revision <= r.revision;
        !is_retraction(a) && !retractions.iter().any(retracted)
    });
    retractions.retain(|r| !heads.iter().any(|a| a.same_slot(r)));
    heads.append(&mut retractions);
    Ok(heads)
}

/// Validates an envelope and gives the text that is stored, which a later read accepts.
fn encode(artifact: &ArtifactEnvelope) -> Result<String, RestMemoryError> {
    artifact.validate()?;
    let text = serde_json::to_string(artifact).expect("an artifact has only JSON types");
    ArtifactEnvelope::from_json(&text)?;
    Ok(text)
}

pub(crate) fn replace(
    conn: &mut Connection,
    new_sequence: u64,
    envelopes: &[ArtifactEnvelope],
) -> Result<(), TypedFailure> {
    if new_sequence == 0 {
        return Err(invalid("snapshot sequence 0 is not valid".into()));
    }
    let mut slots = HashSet::new();
    let mut texts = Vec::with_capacity(envelopes.len());
    for (at, artifact) in envelopes.iter().enumerate() {
        texts.push(encode(artifact).map_err(|e| invalid(format!("artifact {at}: {e}")))?);
        if !slots.insert((slot(artifact), is_retraction(artifact))) {
            return Err(invalid(format!("artifact {at} repeats a slot")));
        }
    }

    // Takes the write lock before the sequence is read, so no other process can get ahead.
    // Dropping the transaction before the commit rolls it back.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err("begin shared snapshot"))?;
    let last = sequence(&tx)?;
    let outdated = |message: String| {
        TypedFailure::new(
            "SharedSnapshotOutdated",
            message,
            "keep the cached snapshot, or fetch a newer one",
        )
    };
    if new_sequence < last {
        return Err(outdated(format!(
            "snapshot {new_sequence} is older than the cached {last}"
        )));
    }
    if new_sequence == last {
        match read(&tx, SNAPSHOT, None, None) {
            Ok(_) if stored_texts(&tx)? == texts.iter().cloned().collect() => return Ok(()),
            Ok(_) => {
                return Err(outdated(format!(
                    "another snapshot {last} is already cached"
                )));
            }
            // The same snapshot repairs a damaged cache.
            Err(e) if e.code == CORRUPT => {}
            Err(e) => return Err(e),
        }
    }

    tx.execute(&format!("DELETE FROM {SNAPSHOT}"), [])
        .map_err(db_err("clear shared snapshot"))?;
    for (artifact, text) in envelopes.iter().zip(&texts) {
        let [binary, role, key, game, module, arch] = slot(artifact);
        let retraction = is_retraction(artifact);
        tx.prepare_cached(&format!(
            "INSERT INTO {SNAPSHOT}({SLOT}, retraction, envelope)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
        ))
        .and_then(|mut stmt| {
            stmt.execute(params![
                binary, role, key, game, module, arch, retraction, text
            ])
        })
        .map_err(db_err("write shared artifact"))?;
        if retraction && known_retraction(&tx, artifact)?.is_none_or(|r| r < artifact.revision) {
            tx.prepare_cached(&format!(
                "INSERT OR REPLACE INTO {RETRACTIONS}({SLOT}, envelope)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
            ))
            .and_then(|mut stmt| stmt.execute(params![binary, role, key, game, module, arch, text]))
            .map_err(db_err("write shared retraction"))?;
        }
    }
    tx.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
        params![SEQUENCE_KEY, new_sequence.to_string()],
    )
    .map_err(db_err("write shared sequence"))?;
    tx.commit().map_err(db_err("commit shared snapshot"))
}

fn stored_texts(conn: &Connection) -> Result<BTreeSet<String>, TypedFailure> {
    conn.prepare(&format!("SELECT envelope FROM {SNAPSHOT}"))
        .and_then(|mut stmt| stmt.query_map([], |r| r.get(0))?.collect())
        .map_err(db_err("compare shared snapshot"))
}

/// The revision of the retraction that is known of the slot of `artifact`. A damaged one
/// counts as unknown, so that it is replaced.
fn known_retraction(
    conn: &Connection,
    artifact: &ArtifactEnvelope,
) -> Result<Option<u64>, TypedFailure> {
    let text: Option<String> = conn
        .prepare_cached(&format!(
            "SELECT envelope FROM {RETRACTIONS}
             WHERE binary_sha256 = ?1 AND artifact_role = ?2 AND artifact_key = ?3
               AND game_slug = ?4 AND module_name = ?5 AND arch = ?6"
        ))
        .and_then(|mut stmt| stmt.query_row(slot(artifact), |r| r.get(0)).optional())
        .map_err(db_err("read shared retraction"))?;
    let known = text.and_then(|text| ArtifactEnvelope::from_json(&text).ok());
    Ok(known
        .filter(|known| known.same_slot(artifact))
        .map(|known| known.revision))
}
