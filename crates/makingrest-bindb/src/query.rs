//! Structured searches over facts.

use crate::facts::{FactRecord, search_facts};
use makingrest_wbcore::TypedFailure;
use rusqlite::Connection;

/// Finds facts whose kind matches (when given) and whose key or value contains `query`
/// (case-insensitive). An empty query returns all facts of that kind.
pub fn find(
    conn: &Connection,
    kind: Option<&str>,
    query: &str,
) -> Result<Vec<FactRecord>, TypedFailure> {
    search_facts(conn, kind, query)
}
