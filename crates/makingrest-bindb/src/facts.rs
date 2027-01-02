//! Binary DB rows, writes, revisions, and provenance.

use crate::schema;
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Source, TypedFailure};
use rusqlite::{Connection, OpenFlags, Row, ToSql, Transaction, params, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// One binary row. Engine and anti-cheat are independent facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryRow {
    pub binary_id: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_base: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pe_timestamp: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anti_cheat: Option<String>,
    #[serde(default)]
    pub first_seen: u64,
    #[serde(default)]
    pub updated_at: u64,
}

/// A fact to write. Always carries a source; the API rejects a fact without one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactWrite {
    pub binary_id: String,
    pub kind: String,
    pub key: String,
    pub value: Value,
    #[serde(default)]
    pub status: makingrest_wbcore::FactStatus,
    #[serde(default)]
    pub confidence: makingrest_wbcore::Confidence,
    pub source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_from: Option<String>,
}

/// One source record attached to a revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRecord {
    pub tool: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(default)]
    pub provenance: Provenance,
    pub at: u64,
}

/// One revision of a fact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactRevision {
    #[serde(default)]
    pub id: i64,
    pub revision: u32,
    pub value: Value,
    pub status: makingrest_wbcore::FactStatus,
    pub confidence: makingrest_wbcore::Confidence,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_from: Option<String>,
    #[serde(default)]
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<u32>,
    #[serde(default)]
    pub sources: Vec<SourceRecord>,
}

/// The current version of a fact with all its sources.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactRecord {
    pub id: i64,
    pub binary_id: String,
    pub kind: String,
    pub key: String,
    pub value: Value,
    pub status: makingrest_wbcore::FactStatus,
    pub confidence: makingrest_wbcore::Confidence,
    pub revision: u32,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_from: Option<String>,
    #[serde(default)]
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
    #[serde(default)]
    pub sources: Vec<SourceRecord>,
}

/// A fact plus every revision, for `db explain`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Explain {
    pub fact: FactRecord,
    pub revisions: Vec<FactRevision>,
}

const FACT_SELECT: &str =
    "SELECT f.id, f.binary_id, f.kind, f.key, f.created_at, f.updated_at,
            r.revision, r.value_json, r.status, r.confidence, r.carried_from, r.stale, r.stale_reason
     FROM facts f
     JOIN fact_revisions r ON r.fact_id = f.id";
// A fresh confirmed value wins over weaker later imports. Staleness or refutation releases it,
// along with every older confirmation, so a retired value never uncovers the one before it.
// Every read and status operation uses this same rule.
const CURRENT_REVISION: &str =
    "r.revision = COALESCE(
        (SELECT MAX(revision) FROM fact_revisions WHERE fact_id = f.id AND status = 'confirmed' AND stale = 0
           AND revision > COALESCE((SELECT MAX(revision) FROM fact_revisions WHERE fact_id = f.id
             AND (status = 'refuted' OR (status = 'confirmed' AND stale = 1))), 0)),
        (SELECT MAX(revision) FROM fact_revisions WHERE fact_id = f.id)
    )";

struct FactRow {
    id: i64,
    binary_id: String,
    kind: String,
    key: String,
    created_at: i64,
    updated_at: i64,
    revision: i64,
    value_json: String,
    status: String,
    confidence: String,
    carried_from: Option<String>,
    stale: i64,
    stale_reason: Option<String>,
}

/// Opens (and migrates) the DB at `path`.
pub fn open_conn(path: &std::path::Path) -> Result<Connection, TypedFailure> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            TypedFailure::new(
                "DbOpenFailed",
                format!("could not create {}: {e}", parent.display()),
                "check that the state folder is writable",
            )
        })?;
    }
    let conn = Connection::open(path).map_err(|e| {
        TypedFailure::new(
            "DbOpenFailed",
            format!("could not open binary DB {}: {e}", path.display()),
            "check the path and permissions",
        )
    })?;
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(db_err("busy_timeout"))?;
    let _: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
        .unwrap_or_default();
    schema::migrate(&conn)?;
    Ok(conn)
}

/// Opens the SQLite file at `path` for reading only, as one snapshot, or gives `None` when
/// there is no such file. The file is never created, migrated, or changed.
pub(crate) fn open_read_only(path: &std::path::Path) -> Result<Option<Connection>, TypedFailure> {
    let failed = |message: String| {
        TypedFailure::new(
            "DbOpenFailed",
            message,
            "check that the DB file is readable and not corrupt",
        )
    };
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(failed(format!("{} is not a file", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(format!("could not read {}: {e}", path.display()))),
    }
    let beside = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        std::path::Path::new(&name).exists()
    };
    // Even a read-only connection makes `-wal` and `-shm` files for a DB in WAL mode, unless
    // it is told that the file cannot change. With no log beside it, no one has it open.
    let settled = !beside("-wal") && !beside("-journal");
    let uri = file_uri(path, settled)
        .ok_or_else(|| failed(format!("{} is not a Unicode path", path.display())))?;
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| failed(format!("could not open {}: {e}", path.display())))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(db_err("busy_timeout"))?;
    // Never committed: it only makes every read see the same state.
    conn.execute_batch("BEGIN").map_err(db_err("begin"))?;
    Ok(Some(conn))
}

/// `path` as an SQLite URI, or `None` when it is not Unicode.
fn file_uri(path: &std::path::Path, immutable: bool) -> Option<String> {
    let path = path.to_str()?;
    let mut uri = String::from("file:");
    // What follows two slashes would be taken for a host.
    if path.starts_with("//") {
        uri.push_str("//");
    }
    for c in path.chars() {
        match c {
            '%' => uri.push_str("%25"),
            '?' => uri.push_str("%3f"),
            '#' => uri.push_str("%23"),
            c => uri.push(c),
        }
    }
    if immutable {
        uri.push_str("?immutable=1");
    }
    Some(uri)
}

pub(crate) fn db_err(what: &str) -> impl Fn(rusqlite::Error) -> TypedFailure + '_ {
    move |e| {
        TypedFailure::new(
            "DbError",
            format!("binary DB {what} failed: {e}"),
            "check that the DB file is writable and not corrupt",
        )
    }
}

/// Ensures a binary row exists; updates metadata when it already does.
pub fn upsert_binary(conn: &Connection, row: &BinaryRow) -> Result<(), TypedFailure> {
    let now = makingrest_wbcore::error::now_ms();
    conn.execute(
        "INSERT INTO binaries(binary_id, path, size, arch, image_base, pe_timestamp, engine, anti_cheat, first_seen, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(binary_id) DO UPDATE SET
           path = CASE WHEN excluded.path <> '' THEN excluded.path ELSE binaries.path END,
           size = CASE WHEN excluded.size <> 0 THEN excluded.size ELSE binaries.size END,
           arch = COALESCE(excluded.arch, binaries.arch),
           image_base = COALESCE(excluded.image_base, binaries.image_base),
           pe_timestamp = COALESCE(excluded.pe_timestamp, binaries.pe_timestamp),
           engine = COALESCE(excluded.engine, binaries.engine),
           anti_cheat = COALESCE(excluded.anti_cheat, binaries.anti_cheat),
           updated_at = MAX(binaries.updated_at, excluded.updated_at)",
        params![
            row.binary_id,
            row.path,
            row.size as i64,
            row.arch,
            row.image_base.map(|v| v as i64),
            row.pe_timestamp.map(|v| v as i64),
            row.engine,
            row.anti_cheat,
            if row.first_seen == 0 { now } else { row.first_seen } as i64,
            if row.updated_at == 0 { now } else { row.updated_at } as i64,
        ],
    )
    .map_err(db_err("upsert_binary"))?;
    Ok(())
}

/// Records a fact: creates a new revision and source; never overwrites or deletes old
/// revisions. Two tools writing the same fact produce two revisions and two sources.
pub fn record_fact(conn: &mut Connection, write: &FactWrite) -> Result<FactRecord, TypedFailure> {
    require_source(write)?;
    let tx = conn.transaction().map_err(db_err("begin"))?;
    let fact_id = insert_fact(&tx, write)?;
    tx.commit().map_err(db_err("commit"))?;
    written_fact(conn, fact_id)
}

/// Records every fact in one transaction, or none of them when any write fails. Each one is
/// stored, and returned, as `record_fact` would have done in the same order.
pub fn record_facts(
    conn: &mut Connection,
    writes: &[FactWrite],
) -> Result<Vec<FactRecord>, TypedFailure> {
    for write in writes {
        require_source(write)?;
    }
    // Dropping the transaction before the commit rolls it back.
    let tx = conn.transaction().map_err(db_err("begin"))?;
    let mut facts = Vec::with_capacity(writes.len());
    for write in writes {
        let fact_id = insert_fact(&tx, write)?;
        facts.push(written_fact(&tx, fact_id)?);
    }
    tx.commit().map_err(db_err("commit"))?;
    Ok(facts)
}

pub(crate) fn require_source(write: &FactWrite) -> Result<(), TypedFailure> {
    if write.source.tool.trim().is_empty() {
        return Err(TypedFailure::new(
            "FactSourceRequired",
            format!("fact {}::{} has no source tool", write.kind, write.key),
            "pass a source with the writing tool's name and version",
        ));
    }
    Ok(())
}

/// Adds the revision and source of one fact and returns the fact's id. The caller holds the
/// transaction. The first statement is a write, so that the transaction waits for the lock:
/// SQLite does not wait when one that has already read starts to write.
pub(crate) fn insert_fact(tx: &Transaction<'_>, write: &FactWrite) -> Result<i64, TypedFailure> {
    let now = makingrest_wbcore::error::now_ms();
    upsert_binary(
        tx,
        &BinaryRow {
            binary_id: write.binary_id.clone(),
            path: String::new(),
            size: 0,
            arch: None,
            image_base: None,
            pe_timestamp: None,
            engine: None,
            anti_cheat: None,
            first_seen: now,
            updated_at: now,
        },
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO facts(binary_id, kind, key, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
        params![write.binary_id, write.kind, write.key, now as i64],
    )
    .map_err(db_err("insert fact"))?;
    let fact_id: i64 = tx
        .query_row(
            "SELECT id FROM facts WHERE binary_id = ?1 AND kind = ?2 AND key = ?3",
            params![write.binary_id, write.kind, write.key],
            |r| r.get(0),
        )
        .map_err(db_err("find fact"))?;
    let value_json = serde_json::to_string(&write.value).map_err(|e| {
        TypedFailure::new(
            "DbValueInvalid",
            format!("could not encode fact value: {e}"),
            "use a JSON-serializable value",
        )
    })?;
    let status = serde_json::to_value(write.status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "inferred".into());
    let confidence = serde_json::to_value(write.confidence)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "low".into());
    let provenance = serde_json::to_value(write.source.provenance)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "runtime_read".into());
    // Repeating the same import is an observation of the same value, not a new revision.
    // Different tools still keep independent revisions and sources.
    let unchanged = write.source.tool == "il2cppdumper"
        && tx
            .query_row(
                "SELECT EXISTS(
               SELECT 1 FROM fact_revisions r
               JOIN fact_sources s ON s.fact_id = r.fact_id AND s.revision = r.revision
               WHERE r.fact_id = ?1
                 AND r.revision = (SELECT MAX(revision) FROM fact_revisions WHERE fact_id = ?1)
                 AND r.value_json = ?2 AND r.status = ?3 AND r.confidence = ?4
                 AND r.carried_from IS ?5 AND r.stale = 0
                 AND s.tool = ?6 AND s.version = ?7 AND s.provenance = ?8)",
                params![
                    fact_id,
                    value_json,
                    status,
                    confidence,
                    write.carried_from,
                    write.source.tool,
                    write.source.version,
                    provenance
                ],
                |r| r.get::<_, bool>(0),
            )
            .map_err(db_err("check unchanged fact"))?;
    if unchanged {
        return Ok(fact_id);
    }
    let next_revision: u32 = tx
        .query_row(
            "SELECT COALESCE(MAX(revision), 0) + 1 FROM fact_revisions WHERE fact_id = ?1",
            [fact_id],
            |r| r.get::<_, i64>(0),
        )
        .map_err(db_err("next revision"))? as u32;
    tx.execute(
        "INSERT INTO fact_revisions(fact_id, revision, value_json, status, confidence, created_at, carried_from)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            fact_id,
            next_revision as i64,
            value_json,
            status,
            confidence,
            now as i64,
            write.carried_from,
        ],
    )
    .map_err(db_err("insert revision"))?;
    tx.execute(
        "INSERT INTO fact_sources(fact_id, revision, tool, version, command, run_id, session_id, evidence, provenance, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            fact_id,
            next_revision as i64,
            write.source.tool,
            write.source.version,
            write.source.command,
            write.source.run_id,
            write.source.session_id,
            write.evidence,
            provenance,
            write.source.at as i64,
        ],
    )
    .map_err(db_err("insert source"))?;
    tx.execute(
        "UPDATE facts SET updated_at = ?1 WHERE id = ?2",
        params![now as i64, fact_id],
    )
    .map_err(db_err("touch fact"))?;
    Ok(fact_id)
}

fn written_fact(conn: &Connection, fact_id: i64) -> Result<FactRecord, TypedFailure> {
    fact_by_id(conn, fact_id)?.ok_or_else(|| {
        TypedFailure::new(
            "DbError",
            format!("fact {fact_id} vanished after writing"),
            "check that another process is not deleting rows from the binary DB",
        )
    })
}

/// Latest fact revisions written by `run_id`, even when other runs wrote later revisions.
pub fn facts_for_run(conn: &Connection, run_id: &str) -> Result<Vec<FactRecord>, TypedFailure> {
    load_facts(
        conn,
        "r.revision = (SELECT MAX(revision) FROM fact_sources WHERE fact_id = f.id AND run_id = ?1)",
        "",
        "ORDER BY f.id",
        &[&run_id],
    )
}

/// Confirms, refutes, or marks stale the current revision of a fact. A confirmation or
/// refutation writes a new revision so history and sources stay append-only.
pub fn update_fact_status(
    conn: &mut Connection,
    fact_id: i64,
    op: &str,
) -> Result<(), TypedFailure> {
    match op {
        "stale" => {
            mark_stale(conn, fact_id, "marked stale in the app")?;
            Ok(())
        }
        "confirm" | "refute" => {
            let fact = fact_by_id(conn, fact_id)?.ok_or_else(|| {
                TypedFailure::new(
                    "FactNotFound",
                    format!("no fact with id {fact_id}"),
                    "use `makingrest-wb db find` to list fact ids",
                )
            })?;
            let status = if op == "confirm" {
                makingrest_wbcore::FactStatus::Confirmed
            } else {
                makingrest_wbcore::FactStatus::Refuted
            };
            let confidence = if op == "confirm" {
                makingrest_wbcore::Confidence::High
            } else {
                makingrest_wbcore::Confidence::Medium
            };
            let write = FactWrite {
                binary_id: fact.binary_id,
                kind: fact.kind,
                key: fact.key,
                value: fact.value,
                status,
                confidence,
                source: Source::new(
                    "makingrest-app",
                    env!("CARGO_PKG_VERSION"),
                    Provenance::Human,
                ),
                evidence: Some(format!("marked {op} in the memory tab")),
                carried_from: None,
            };
            record_fact(conn, &write)?;
            Ok(())
        }
        _ => Err(TypedFailure::new(
            "FactOpInvalid",
            format!("`{op}` is not confirm, refute, or stale"),
            "use confirm, refute, or stale",
        )),
    }
}

/// Lists every current fact for a binary, ordered by kind and key.
pub fn facts_for(conn: &Connection, binary_id: &str) -> Result<Vec<FactRecord>, TypedFailure> {
    load_facts(
        conn,
        CURRENT_REVISION,
        "AND f.binary_id = ?1",
        "ORDER BY f.kind COLLATE NOCASE, f.key COLLATE NOCASE",
        &[&binary_id],
    )
}

/// All current facts of one kind for a binary.
pub fn facts_of_kind(
    conn: &Connection,
    binary_id: &str,
    kind: &str,
) -> Result<Vec<FactRecord>, TypedFailure> {
    load_facts(
        conn,
        CURRENT_REVISION,
        "AND f.binary_id = ?1 AND f.kind = ?2",
        "ORDER BY f.key COLLATE NOCASE",
        &[&binary_id, &kind],
    )
}

/// Finds a fact by binary, kind, and key.
pub fn find_fact(
    conn: &Connection,
    binary_id: &str,
    kind: &str,
    key: &str,
) -> Result<Option<FactRecord>, TypedFailure> {
    Ok(load_facts(
        conn,
        CURRENT_REVISION,
        "AND f.binary_id = ?1 AND f.kind = ?2 AND f.key = ?3",
        "",
        &[&binary_id, &kind, &key],
    )?
    .into_iter()
    .next())
}

/// Loads the effective current fact revision using the shared lifecycle rule.
pub fn fact_by_id(conn: &Connection, fact_id: i64) -> Result<Option<FactRecord>, TypedFailure> {
    Ok(
        load_facts(conn, CURRENT_REVISION, "AND f.id = ?1", "", &[&fact_id])?
            .into_iter()
            .next(),
    )
}

pub(crate) fn search_facts(
    conn: &Connection,
    kind: Option<&str>,
    query: &str,
) -> Result<Vec<FactRecord>, TypedFailure> {
    let mut where_clause = String::new();
    let mut params: Vec<&dyn ToSql> = Vec::new();
    let kind = kind.map(str::to_string);
    if let Some(kind) = &kind {
        where_clause.push_str(" AND f.kind = ?");
        params.push(kind);
    }
    let needle = query.trim().to_ascii_lowercase();
    if !needle.is_empty() {
        where_clause
            .push_str(" AND (instr(lower(f.key), ?) > 0 OR instr(lower(r.value_json), ?) > 0)");
        params.push(&needle);
        params.push(&needle);
    }
    load_facts(
        conn,
        CURRENT_REVISION,
        &where_clause,
        "ORDER BY f.binary_id, f.kind COLLATE NOCASE, f.key COLLATE NOCASE",
        &params,
    )
}

fn load_facts(
    conn: &Connection,
    revision_clause: &str,
    where_clause: &str,
    order_clause: &str,
    params: &[&dyn ToSql],
) -> Result<Vec<FactRecord>, TypedFailure> {
    let sql = format!("{FACT_SELECT} WHERE {revision_clause} {where_clause} {order_clause}");
    let mut stmt = conn.prepare(&sql).map_err(db_err("prepare facts"))?;
    let rows = stmt
        .query_map(params, fact_row)
        .map_err(db_err("query facts"))?;
    let mut facts = Vec::new();
    for row in rows {
        facts.push(row.map_err(db_err("read fact"))?);
    }
    hydrate_facts(conn, facts)
}

fn fact_row(row: &Row<'_>) -> rusqlite::Result<FactRow> {
    Ok(FactRow {
        id: row.get(0)?,
        binary_id: row.get(1)?,
        kind: row.get(2)?,
        key: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
        revision: row.get(6)?,
        value_json: row.get(7)?,
        status: row.get(8)?,
        confidence: row.get(9)?,
        carried_from: row.get(10)?,
        stale: row.get(11)?,
        stale_reason: row.get(12)?,
    })
}

fn hydrate_facts(conn: &Connection, facts: Vec<FactRow>) -> Result<Vec<FactRecord>, TypedFailure> {
    let mut sources = HashMap::new();
    for chunk in facts.chunks(200) {
        let mut sql = String::from(
            "SELECT fact_id, revision, tool, version, command, run_id, session_id, evidence, provenance, at
             FROM fact_sources WHERE ",
        );
        let mut params = Vec::with_capacity(chunk.len() * 2);
        for (index, fact) in chunk.iter().enumerate() {
            if index != 0 {
                sql.push_str(" OR ");
            }
            sql.push_str("(fact_id = ? AND revision = ?)");
            params.push(fact.id);
            params.push(fact.revision);
        }
        sql.push_str(" ORDER BY id");
        let mut stmt = conn.prepare(&sql).map_err(db_err("prepare sources"))?;
        let rows = stmt
            .query_map(params_from_iter(params), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    source_row(row, 2)?,
                ))
            })
            .map_err(db_err("query sources"))?;
        for row in rows {
            let (fact_id, revision, source) = row.map_err(db_err("read source"))?;
            sources
                .entry((fact_id, revision))
                .or_insert_with(Vec::new)
                .push(source);
        }
    }
    Ok(facts
        .into_iter()
        .map(|fact| FactRecord {
            id: fact.id,
            binary_id: fact.binary_id,
            kind: fact.kind,
            key: fact.key,
            value: serde_json::from_str(&fact.value_json).unwrap_or(Value::Null),
            status: parse_status(&fact.status),
            confidence: parse_confidence(&fact.confidence),
            revision: fact.revision as u32,
            created_at: fact.created_at as u64,
            updated_at: fact.updated_at as u64,
            carried_from: fact.carried_from,
            stale: fact.stale != 0,
            stale_reason: fact.stale_reason,
            sources: sources
                .remove(&(fact.id, fact.revision))
                .unwrap_or_default(),
        })
        .collect())
}

pub fn sources_for(
    conn: &Connection,
    fact_id: i64,
    revision: u32,
) -> Result<Vec<SourceRecord>, TypedFailure> {
    let mut stmt = conn
        .prepare(
            "SELECT tool, version, command, run_id, session_id, evidence, provenance, at
             FROM fact_sources WHERE fact_id = ?1 AND revision = ?2 ORDER BY id",
        )
        .map_err(db_err("prepare sources"))?;
    let rows = stmt
        .query_map(params![fact_id, revision as i64], |r| source_row(r, 0))
        .map_err(db_err("query sources"))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(db_err("read source"))?);
    }
    Ok(out)
}

fn source_row(row: &Row<'_>, offset: usize) -> rusqlite::Result<SourceRecord> {
    Ok(SourceRecord {
        tool: row.get(offset)?,
        version: row.get(offset + 1)?,
        command: row.get(offset + 2)?,
        run_id: row.get(offset + 3)?,
        session_id: row.get(offset + 4)?,
        evidence: row.get(offset + 5)?,
        provenance: parse_provenance(&row.get::<_, String>(offset + 6)?),
        at: row.get::<_, i64>(offset + 7)? as u64,
    })
}

/// Every revision of a fact with all sources.
pub fn explain(conn: &Connection, fact_id: i64) -> Result<Explain, TypedFailure> {
    let fact = fact_by_id(conn, fact_id)?.ok_or_else(|| {
        TypedFailure::new(
            "FactNotFound",
            format!("no fact with id {fact_id}"),
            "use `makingrest-wb db find` to list fact ids",
        )
    })?;
    let mut stmt = conn
        .prepare(
            "SELECT id, revision, value_json, status, confidence, created_at, carried_from, stale, stale_reason, superseded_by
             FROM fact_revisions WHERE fact_id = ?1 ORDER BY revision",
        )
        .map_err(db_err("prepare revisions"))?;
    let rows = stmt
        .query_map([fact_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<i64>>(9)?,
            ))
        })
        .map_err(db_err("query revisions"))?;
    let mut revisions = Vec::new();
    for row in rows {
        let (
            id,
            revision,
            value_json,
            status,
            confidence,
            created_at,
            carried_from,
            stale,
            stale_reason,
            superseded_by,
        ) = row.map_err(db_err("read revision"))?;
        revisions.push(FactRevision {
            id,
            revision: revision as u32,
            value: serde_json::from_str(&value_json).unwrap_or(Value::Null),
            status: parse_status(&status),
            confidence: parse_confidence(&confidence),
            created_at: created_at as u64,
            carried_from,
            stale: stale != 0,
            stale_reason,
            superseded_by: superseded_by.map(|v| v as u32),
            sources: Vec::new(),
        });
    }
    let mut sources: HashMap<u32, Vec<SourceRecord>> = HashMap::new();
    let mut stmt = conn
        .prepare(
            "SELECT revision, tool, version, command, run_id, session_id, evidence, provenance, at
             FROM fact_sources WHERE fact_id = ?1 ORDER BY id",
        )
        .map_err(db_err("prepare sources"))?;
    let rows = stmt
        .query_map([fact_id], |row| {
            Ok((row.get::<_, i64>(0)? as u32, source_row(row, 1)?))
        })
        .map_err(db_err("query sources"))?;
    for row in rows {
        let (revision, source) = row.map_err(db_err("read source"))?;
        sources.entry(revision).or_default().push(source);
    }
    for revision in &mut revisions {
        revision.sources = sources.remove(&revision.revision).unwrap_or_default();
    }
    Ok(Explain { fact, revisions })
}

/// Marks the current revision stale; old revisions remain in history.
pub fn mark_stale(conn: &Connection, fact_id: i64, reason: &str) -> Result<(), TypedFailure> {
    let revision = fact_by_id(conn, fact_id)?
        .map(|fact| fact.revision)
        .ok_or_else(|| {
            TypedFailure::new(
                "FactNotFound",
                format!("fact {fact_id} has no revision"),
                "check the fact id",
            )
        })?;
    let updated = conn
        .execute(
            "UPDATE fact_revisions SET stale = 1, stale_reason = ?1
             WHERE fact_id = ?2 AND revision = ?3",
            params![reason, fact_id, revision],
        )
        .map_err(db_err("mark stale"))?;
    if updated == 0 {
        return Err(TypedFailure::new(
            "FactNotFound",
            format!("fact {fact_id} has no revision"),
            "check the fact id",
        ));
    }
    Ok(())
}

/// All facts whose current revision is marked stale.
pub fn stale_facts(conn: &Connection) -> Result<Vec<FactRecord>, TypedFailure> {
    load_facts(
        conn,
        CURRENT_REVISION,
        "AND r.stale = 1",
        "ORDER BY f.binary_id, f.kind, f.key",
        &[],
    )
}

pub(crate) fn parse_status(text: &str) -> makingrest_wbcore::FactStatus {
    match text {
        "observed" => makingrest_wbcore::FactStatus::Observed,
        "confirmed" => makingrest_wbcore::FactStatus::Confirmed,
        "refuted" => makingrest_wbcore::FactStatus::Refuted,
        _ => makingrest_wbcore::FactStatus::Inferred,
    }
}

pub(crate) fn parse_confidence(text: &str) -> makingrest_wbcore::Confidence {
    match text {
        "high" => makingrest_wbcore::Confidence::High,
        "medium" => makingrest_wbcore::Confidence::Medium,
        _ => makingrest_wbcore::Confidence::Low,
    }
}

fn parse_provenance(text: &str) -> Provenance {
    match text {
        "static_tool" => Provenance::StaticTool,
        "reflection" => Provenance::Reflection,
        "derived" => Provenance::Derived,
        "human" => Provenance::Human,
        _ => Provenance::RuntimeRead,
    }
}
