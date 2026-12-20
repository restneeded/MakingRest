//! Export and import facts with all revisions and provenance.

use crate::facts::{FactRecord, FactRevision, FactWrite, explain, record_fact};
use makingrest_wbcore::TypedFailure;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

/// One JSONL export line: the current fact plus every revision (with its sources).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportedFact {
    pub fact: FactRecord,
    pub revisions: Vec<FactRevision>,
}

/// Result of an import. Conflicts are facts whose incoming value differed from the
/// current one; they are appended as new revisions, never overwritten.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub facts: usize,
    pub revisions: usize,
    pub conflicts: usize,
}

/// Every fact of every binary, one JSON object per line.
pub fn export_jsonl(conn: &Connection) -> Result<String, TypedFailure> {
    let mut stmt = conn
        .prepare("SELECT id FROM facts ORDER BY binary_id, kind, key, id")
        .map_err(crate::facts::db_err("prepare export"))?;
    let ids: Vec<i64> = stmt
        .query_map([], |r| r.get(0))
        .map_err(crate::facts::db_err("query export"))?
        .filter_map(Result::ok)
        .collect();
    let mut out = String::new();
    for id in ids {
        let explained = explain(conn, id)?;
        let exported = ExportedFact {
            fact: explained.fact,
            revisions: explained.revisions,
        };
        out.push_str(&serde_json::to_string(&exported).map_err(|e| {
            TypedFailure::new(
                "DbExportFailed",
                format!("could not encode fact {id}: {e}"),
                "report this as a bug",
            )
        })?);
        out.push('\n');
    }
    Ok(out)
}

/// Imports JSONL produced by `export_jsonl`. On a fresh DB it reproduces facts,
/// revisions, and sources. On an existing DB it appends new revisions and counts a
/// conflict where the value differs from the current one.
pub fn import_jsonl(conn: &mut Connection, text: &str) -> Result<ImportReport, TypedFailure> {
    let mut report = ImportReport::default();
    for (line_no, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let exported: ExportedFact = serde_json::from_str(line).map_err(|e| {
            TypedFailure::new(
                "DbImportInvalid",
                format!("line {} is not an exported fact: {e}", line_no + 1),
                "pass a file written by `makingrest-wb db export`",
            )
        })?;
        let current = crate::facts::find_fact(
            conn,
            &exported.fact.binary_id,
            &exported.fact.kind,
            &exported.fact.key,
        )?;
        let mut last_value = current.as_ref().map(|f| f.value.clone());
        let mut existing_revisions = current.as_ref().map(|f| f.revision).unwrap_or(0);
        for rev in &exported.revisions {
            // A fresh DB receives every revision in order. An existing DB only gets
            // revisions beyond what it already has, plus any newer value.
            if existing_revisions >= rev.revision
                && current.is_some()
                && rev.revision != exported.revisions.last().map(|r| r.revision).unwrap_or(0)
            {
                continue;
            }
            let source = rev
                .sources
                .first()
                .map(|s| makingrest_wbcore::Source {
                    tool: s.tool.clone(),
                    version: s.version.clone(),
                    command: s.command.clone(),
                    run_id: s.run_id.clone(),
                    session_id: s.session_id.clone(),
                    provenance: s.provenance,
                    at: s.at,
                })
                .unwrap_or_else(|| {
                    makingrest_wbcore::Source::new(
                        "import",
                        "unknown",
                        makingrest_wbcore::Provenance::Human,
                    )
                });
            if let Some(prev) = &last_value
                && prev != &rev.value
            {
                report.conflicts += 1;
            }
            record_fact(
                conn,
                &FactWrite {
                    binary_id: exported.fact.binary_id.clone(),
                    kind: exported.fact.kind.clone(),
                    key: exported.fact.key.clone(),
                    value: rev.value.clone(),
                    status: rev.status,
                    confidence: rev.confidence,
                    source,
                    evidence: rev.sources.first().and_then(|s| s.evidence.clone()),
                    carried_from: rev.carried_from.clone(),
                },
            )?;
            last_value = Some(rev.value.clone());
            existing_revisions = existing_revisions.max(rev.revision);
            report.revisions += 1;
        }
        report.facts += 1;
    }
    Ok(report)
}
