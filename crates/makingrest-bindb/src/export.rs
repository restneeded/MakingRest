//! Export and import facts with all revisions and provenance.

use crate::facts::{BinaryRow, FactRecord, FactRevision, explain, upsert_binary};
use makingrest_wbcore::TypedFailure;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

/// One JSONL export line: the current fact plus every revision (with its sources).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportedFact {
    pub fact: FactRecord,
    pub revisions: Vec<FactRevision>,
}

/// Result of an import. Conflicts are newly appended revisions whose value differed from
/// the previous local value. Revisions already present locally are left untouched.
/// Skipped are incoming revisions that were left out because the local history already
/// uses their number for a different claim.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub facts: usize,
    pub revisions: usize,
    pub conflicts: usize,
    #[serde(default)]
    pub skipped: usize,
}

/// Every fact of every binary, one JSON object per line. The read transaction gives all
/// lines a consistent snapshot even if another connection writes during the export.
pub fn export_jsonl(conn: &Connection) -> Result<String, TypedFailure> {
    let tx = conn
        .unchecked_transaction()
        .map_err(crate::facts::db_err("begin export"))?;
    let mut stmt = tx
        .prepare("SELECT id FROM facts ORDER BY binary_id, kind, key, id")
        .map_err(crate::facts::db_err("prepare export"))?;
    let ids: Vec<i64> = stmt
        .query_map([], |r| r.get(0))
        .map_err(crate::facts::db_err("query export"))?
        .filter_map(Result::ok)
        .collect();
    drop(stmt);
    let mut out = String::new();
    for id in ids {
        let explained = explain(&tx, id)?;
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
    tx.commit().map_err(crate::facts::db_err("commit export"))?;
    Ok(out)
}

/// Imports JSONL produced by `export_jsonl` atomically. Revision numbers and lifecycle
/// state are preserved. Existing revisions win, so repeated imports are idempotent and an
/// older export can never roll back newer local knowledge.
pub fn import_jsonl(conn: &mut Connection, text: &str) -> Result<ImportReport, TypedFailure> {
    // Takes the write lock up front: the import reads before it writes, and a lock upgrade
    // fails at once instead of waiting when another process wrote in between.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(crate::facts::db_err("begin import"))?;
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
        if exported.revisions.is_empty() {
            return Err(TypedFailure::new(
                "DbImportInvalid",
                format!("line {} contains no revisions", line_no + 1),
                "pass a file written by `makingrest-wb db export`",
            ));
        }

        if exported.revisions.iter().any(|r| r.revision == 0) {
            return Err(TypedFailure::new(
                "DbImportInvalid",
                format!("line {} contains a revision numbered 0", line_no + 1),
                "pass a file written by `makingrest-wb db export`",
            ));
        }

        let identity = params![
            exported.fact.binary_id,
            exported.fact.kind,
            exported.fact.key
        ];
        let existing = tx
            .query_row(
                "SELECT f.id, r.revision, r.value_json
                 FROM facts f
                 JOIN fact_revisions r ON r.fact_id = f.id
                 WHERE f.binary_id = ?1 AND f.kind = ?2 AND f.key = ?3
                 ORDER BY r.revision DESC LIMIT 1",
                identity,
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(crate::facts::db_err("find imported fact"))?;
        let (fact_id, mut local_revision, mut last_value, mut latest_activity) = match existing {
            Some((fact_id, revision, value_json)) => (
                fact_id,
                revision,
                serde_json::from_str(&value_json).ok(),
                exported.fact.updated_at,
            ),
            None => {
                upsert_binary(
                    &tx,
                    &BinaryRow {
                        binary_id: exported.fact.binary_id.clone(),
                        path: String::new(),
                        size: 0,
                        arch: None,
                        image_base: None,
                        pe_timestamp: None,
                        engine: None,
                        anti_cheat: None,
                        first_seen: exported.fact.created_at,
                        updated_at: exported.fact.updated_at,
                    },
                )?;
                tx.execute(
                    "INSERT INTO facts(binary_id, kind, key, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        exported.fact.binary_id,
                        exported.fact.kind,
                        exported.fact.key,
                        exported.fact.created_at as i64,
                        exported.fact.updated_at as i64,
                    ],
                )
                .map_err(crate::facts::db_err("insert imported fact"))?;
                (tx.last_insert_rowid(), 0, None, exported.fact.updated_at)
            }
        };

        for revision in &exported.revisions {
            latest_activity = latest_activity.max(revision.created_at);
            if i64::from(revision.revision) <= local_revision {
                if !has_revision(&tx, fact_id, revision)? {
                    report.skipped += 1;
                }
                continue;
            }
            if last_value
                .as_ref()
                .is_some_and(|value| value != &revision.value)
            {
                report.conflicts += 1;
            }
            let value_json = serde_json::to_string(&revision.value).map_err(|e| {
                TypedFailure::new(
                    "DbImportInvalid",
                    format!("line {} has an invalid revision value: {e}", line_no + 1),
                    "pass a file written by `makingrest-wb db export`",
                )
            })?;
            tx.execute(
                "INSERT INTO fact_revisions(
                    fact_id, revision, value_json, status, confidence, created_at,
                    carried_from, stale, stale_reason, superseded_by
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    fact_id,
                    revision.revision as i64,
                    value_json,
                    text_value(&revision.status),
                    text_value(&revision.confidence),
                    revision.created_at as i64,
                    revision.carried_from,
                    revision.stale,
                    revision.stale_reason,
                    revision.superseded_by.map(i64::from),
                ],
            )
            .map_err(crate::facts::db_err("insert imported revision"))?;
            for source in &revision.sources {
                tx.execute(
                    "INSERT INTO fact_sources(
                        fact_id, revision, tool, version, command, run_id, session_id,
                        evidence, provenance, at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        fact_id,
                        revision.revision as i64,
                        source.tool,
                        source.version,
                        source.command,
                        source.run_id,
                        source.session_id,
                        source.evidence,
                        text_value(&source.provenance),
                        source.at as i64,
                    ],
                )
                .map_err(crate::facts::db_err("insert imported source"))?;
            }
            local_revision = i64::from(revision.revision);
            last_value = Some(revision.value.clone());
            report.revisions += 1;
        }
        tx.execute(
            "UPDATE facts SET updated_at = MAX(updated_at, ?2) WHERE id = ?1",
            params![fact_id, latest_activity as i64],
        )
        .map_err(crate::facts::db_err("touch imported fact"))?;
        report.facts += 1;
    }
    tx.commit().map_err(crate::facts::db_err("commit import"))?;
    Ok(report)
}

/// Whether the local history holds the same claim under the same revision number.
fn has_revision(
    conn: &Connection,
    fact_id: i64,
    revision: &FactRevision,
) -> Result<bool, TypedFailure> {
    let local: Option<(String, String)> = conn
        .query_row(
            "SELECT value_json, status FROM fact_revisions WHERE fact_id = ?1 AND revision = ?2",
            params![fact_id, i64::from(revision.revision)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(crate::facts::db_err("compare imported revision"))?;
    Ok(local.is_some_and(|(value_json, status)| {
        status == text_value(&revision.status)
            && serde_json::from_str::<serde_json::Value>(&value_json)
                .is_ok_and(|value| value == revision.value)
    }))
}

fn text_value<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}
