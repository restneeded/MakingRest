//! Binary DB rows, writes, revisions, and provenance.

use crate::schema;
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Source, TypedFailure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
           updated_at = excluded.updated_at",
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
    if write.source.tool.trim().is_empty() {
        return Err(TypedFailure::new(
            "FactSourceRequired",
            format!("fact {}::{} has no source tool", write.kind, write.key),
            "pass a source with the writing tool's name and version",
        ));
    }
    let now = makingrest_wbcore::error::now_ms();
    let tx = conn.transaction().map_err(db_err("begin"))?;
    upsert_binary(
        &tx,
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
    let next_revision: u32 = tx
        .query_row(
            "SELECT COALESCE(MAX(revision), 0) + 1 FROM fact_revisions WHERE fact_id = ?1",
            [fact_id],
            |r| r.get::<_, i64>(0),
        )
        .map_err(db_err("next revision"))? as u32;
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
    tx.commit().map_err(db_err("commit"))?;
    fact_by_id(conn, fact_id)?.ok_or_else(|| {
        TypedFailure::new(
            "DbError",
            format!("fact {fact_id} vanished after writing"),
            "check that another process is not deleting rows from the binary DB",
        )
    })
}

/// Current facts whose sources include `run_id`.
pub fn facts_for_run(conn: &Connection, run_id: &str) -> Result<Vec<FactRecord>, TypedFailure> {
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT f.id FROM facts f JOIN fact_sources s ON s.fact_id = f.id WHERE s.run_id = ?1 ORDER BY f.id",
        )
        .map_err(db_err("prepare facts for run"))?;
    let ids: Vec<i64> = stmt
        .query_map([run_id], |r| r.get(0))
        .map_err(db_err("query facts for run"))?
        .filter_map(Result::ok)
        .collect();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(fact) = fact_by_id(conn, id)? {
            out.push(fact);
        }
    }
    Ok(out)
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
    let mut stmt = conn
        .prepare(
            "SELECT id FROM facts WHERE binary_id = ?1 ORDER BY kind COLLATE NOCASE, key COLLATE NOCASE",
        )
        .map_err(db_err("prepare facts"))?;
    let ids: Vec<i64> = stmt
        .query_map([binary_id], |r| r.get(0))
        .map_err(db_err("query facts"))?
        .filter_map(Result::ok)
        .collect();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(fact) = fact_by_id(conn, id)? {
            out.push(fact);
        }
    }
    Ok(out)
}

/// All facts of one kind for a binary.
pub fn facts_of_kind(
    conn: &Connection,
    binary_id: &str,
    kind: &str,
) -> Result<Vec<FactRecord>, TypedFailure> {
    Ok(facts_for(conn, binary_id)?
        .into_iter()
        .filter(|f| f.kind == kind)
        .collect())
}

/// Finds a fact by binary, kind, and key.
pub fn find_fact(
    conn: &Connection,
    binary_id: &str,
    kind: &str,
    key: &str,
) -> Result<Option<FactRecord>, TypedFailure> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT id FROM facts WHERE binary_id = ?1 AND kind = ?2 AND key = ?3",
            params![binary_id, kind, key],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err("find fact"))?;
    match id {
        Some(id) => fact_by_id(conn, id),
        None => Ok(None),
    }
}

/// Loads the current fact row.
pub fn fact_by_id(conn: &Connection, fact_id: i64) -> Result<Option<FactRecord>, TypedFailure> {
    let row = conn
        .query_row(
            "SELECT f.id, f.binary_id, f.kind, f.key, f.created_at, f.updated_at,
                    r.revision, r.value_json, r.status, r.confidence, r.carried_from, r.stale, r.stale_reason
             FROM facts f
             JOIN fact_revisions r ON r.id = (
                SELECT id FROM fact_revisions WHERE fact_id = f.id
                ORDER BY CASE status WHEN 'confirmed' THEN 0 WHEN 'observed' THEN 1 WHEN 'inferred' THEN 2 ELSE 3 END,
                         revision DESC
                LIMIT 1
             )
             WHERE f.id = ?1",
            [fact_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, Option<String>>(10)?,
                    r.get::<_, i64>(11)?,
                    r.get::<_, Option<String>>(12)?,
                ))
            },
        )
        .optional()
        .map_err(db_err("fact_by_id"))?;
    let Some((
        id,
        binary_id,
        kind,
        key,
        created_at,
        updated_at,
        revision,
        value_json,
        status,
        confidence,
        carried_from,
        stale,
        stale_reason,
    )) = row
    else {
        return Ok(None);
    };
    let sources = sources_for(conn, id, revision as u32)?;
    Ok(Some(FactRecord {
        id,
        binary_id,
        kind,
        key,
        value: serde_json::from_str(&value_json).unwrap_or(Value::Null),
        status: parse_status(&status),
        confidence: parse_confidence(&confidence),
        revision: revision as u32,
        created_at: created_at as u64,
        updated_at: updated_at as u64,
        carried_from,
        stale: stale != 0,
        stale_reason,
        sources,
    }))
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
        .query_map(params![fact_id, revision as i64], |r| {
            Ok(SourceRecord {
                tool: r.get(0)?,
                version: r.get(1)?,
                command: r.get(2)?,
                run_id: r.get(3)?,
                session_id: r.get(4)?,
                evidence: r.get(5)?,
                provenance: parse_provenance(&r.get::<_, String>(6)?),
                at: r.get::<_, i64>(7)? as u64,
            })
        })
        .map_err(db_err("query sources"))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(db_err("read source"))?);
    }
    Ok(out)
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
            sources: sources_for(conn, fact_id, revision as u32)?,
        });
    }
    Ok(Explain { fact, revisions })
}

/// Marks the current revision stale; old revisions remain in history.
pub fn mark_stale(conn: &Connection, fact_id: i64, reason: &str) -> Result<(), TypedFailure> {
    let revision: Option<i64> = conn
        .query_row(
            "SELECT MAX(revision) FROM fact_revisions WHERE fact_id = ?1",
            [fact_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err("latest revision"))?
        .flatten();
    let Some(revision) = revision else {
        return Err(TypedFailure::new(
            "FactNotFound",
            format!("fact {fact_id} has no revision"),
            "check the fact id",
        ));
    };
    conn.execute(
        "UPDATE fact_revisions SET stale = 1, stale_reason = ?1 WHERE fact_id = ?2 AND revision = ?3",
        params![reason, fact_id, revision],
    )
    .map_err(db_err("mark stale"))?;
    Ok(())
}

/// All current facts marked stale.
pub fn stale_facts(conn: &Connection) -> Result<Vec<FactRecord>, TypedFailure> {
    let mut stmt = conn
        .prepare("SELECT id FROM facts ORDER BY binary_id, kind, key")
        .map_err(db_err("prepare stale"))?;
    let ids: Vec<i64> = stmt
        .query_map([], |r| r.get(0))
        .map_err(db_err("query stale"))?
        .filter_map(Result::ok)
        .collect();
    let mut out = Vec::new();
    for id in ids {
        if let Some(fact) = fact_by_id(conn, id)?
            && fact.stale
        {
            out.push(fact);
        }
    }
    Ok(out)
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
