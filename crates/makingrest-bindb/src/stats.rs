//! Counts for `db stats`.

use crate::facts::{BinaryRow, FactRecord, facts_for};
use makingrest_wbcore::TypedFailure;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbStats {
    pub schema: i64,
    pub binaries: usize,
    pub facts: usize,
    pub revisions: usize,
    pub sources: usize,
    pub stale: usize,
    pub db_bytes: u64,
    pub by_kind: BTreeMap<String, usize>,
    pub by_status: BTreeMap<String, usize>,
    pub engines: BTreeMap<String, usize>,
    pub anti_cheats: BTreeMap<String, usize>,
}

pub fn stats(conn: &Connection) -> Result<DbStats, TypedFailure> {
    let mut out = DbStats::default();
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0) };
    out.schema = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| {
                let s: String = r.get(0)?;
                Ok(s.parse::<i64>().unwrap_or(0))
            },
        )
        .unwrap_or(0);
    out.binaries = count("SELECT COUNT(*) FROM binaries") as usize;
    out.facts = count("SELECT COUNT(*) FROM facts") as usize;
    out.revisions = count("SELECT COUNT(*) FROM fact_revisions") as usize;
    out.sources = count("SELECT COUNT(*) FROM fact_sources") as usize;
    let page_count = count("PRAGMA page_count");
    let page_size = count("PRAGMA page_size");
    out.db_bytes = (page_count * page_size).max(0) as u64;

    let mut stmt = conn
        .prepare("SELECT binary_id FROM binaries ORDER BY binary_id")
        .map_err(crate::facts::db_err("prepare stats"))?;
    let binaries: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .map_err(crate::facts::db_err("query stats"))?
        .filter_map(Result::ok)
        .collect();
    for binary_id in binaries {
        let rows: Vec<BinaryRow> = conn
            .query_row(
                "SELECT binary_id, path, size, engine, anti_cheat FROM binaries WHERE binary_id = ?1",
                [&binary_id],
                |r| {
                    Ok(BinaryRow {
                        binary_id: r.get(0)?,
                        path: r.get(1)?,
                        size: r.get::<_, i64>(2)? as u64,
                        arch: None,
                        image_base: None,
                        pe_timestamp: None,
                        engine: r.get(3)?,
                        anti_cheat: r.get(4)?,
                        first_seen: 0,
                        updated_at: 0,
                    })
                },
            )
            .into_iter()
            .collect();
        if let Some(row) = rows.first() {
            if let Some(engine) = &row.engine {
                *out.engines.entry(engine.clone()).or_default() += 1;
            }
            if let Some(ac) = &row.anti_cheat {
                *out.anti_cheats.entry(ac.clone()).or_default() += 1;
            }
        }
        for fact in facts_for(conn, &binary_id)? {
            *out.by_kind.entry(fact.kind.clone()).or_default() += 1;
            let status = serde_json::to_value(fact.status)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            *out.by_status.entry(status).or_default() += 1;
            if fact.stale {
                out.stale += 1;
            }
        }
    }
    Ok(out)
}

/// All stale facts as a compact list (used by `db stale`).
pub fn stale_for(
    conn: &Connection,
    binary_id: Option<&str>,
) -> Result<Vec<FactRecord>, TypedFailure> {
    Ok(crate::facts::stale_facts(conn)?
        .into_iter()
        .filter(|f| binary_id.is_none_or(|b| f.binary_id == b))
        .collect())
}
