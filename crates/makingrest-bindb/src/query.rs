//! Structured searches over facts.

use crate::facts::{FactRecord, facts_for};
use makingrest_wbcore::TypedFailure;
use rusqlite::Connection;

/// Finds facts whose kind matches (when given) and whose key or value contains `query`
/// (case-insensitive). An empty query returns all facts of that kind.
pub fn find(
    conn: &Connection,
    kind: Option<&str>,
    query: &str,
) -> Result<Vec<FactRecord>, TypedFailure> {
    let mut stmt = if kind.is_some() {
        conn.prepare(
            "SELECT binary_id FROM facts WHERE kind = ?1 GROUP BY binary_id ORDER BY binary_id",
        )
        .map_err(crate::facts::db_err("prepare find"))?
    } else {
        conn.prepare("SELECT binary_id FROM facts GROUP BY binary_id ORDER BY binary_id")
            .map_err(crate::facts::db_err("prepare find"))?
    };
    let binary_ids: Vec<String> = if let Some(kind) = kind {
        stmt.query_map([kind], |r| r.get(0))
            .map_err(crate::facts::db_err("query find"))?
            .filter_map(Result::ok)
            .collect()
    } else {
        stmt.query_map([], |r| r.get(0))
            .map_err(crate::facts::db_err("query find"))?
            .filter_map(Result::ok)
            .collect()
    };
    let needle = query.trim().to_ascii_lowercase();
    let mut out = Vec::new();
    for binary_id in binary_ids {
        for fact in facts_for(conn, &binary_id)? {
            if let Some(k) = kind
                && fact.kind != k
            {
                continue;
            }
            if needle.is_empty()
                || fact.key.to_ascii_lowercase().contains(&needle)
                || serde_json::to_string(&fact.value)
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .contains(&needle)
            {
                out.push(fact);
            }
        }
    }
    Ok(out)
}
