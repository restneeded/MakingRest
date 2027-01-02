//! Carry old knowledge across a game update: signatures relocate, class layouts diff.

use crate::facts::{BinaryRow, FactWrite, find_fact};
use crate::projection;
use makingrest_wbcore::{FactStatus, Source, TypedFailure};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// One signature moved by a binary update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarriedFact {
    pub key: String,
    pub old_rva: u64,
    pub new_rva: u64,
    pub source_old: Option<String>,
}

/// Everything `db carry` learned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarryReport {
    pub from: String,
    pub to: String,
    pub carried: Vec<CarriedFact>,
    pub ambiguous: Vec<String>,
    pub missing: Vec<String>,
    pub stale: Vec<String>,
    pub changed_type: Vec<String>,
    /// The visual roles that followed their signatures.
    #[serde(default)]
    pub visual_roles: Vec<String>,
}

/// Relocates `signature` facts from `from_binary` into `to_binary` using `scan`, which
/// returns every match of the signature's (bytes, mask) in the new binary. A unique match
/// is stored as an inferred carried fact; ambiguous matches are reported and never
/// guessed. Signatures that no longer match mark the old fact stale. The visual roles that
/// carried signatures locate follow them.
pub fn carry_from_signatures<F>(
    conn: &mut Connection,
    from_binary: &str,
    to_binary: &str,
    scan: F,
    source: &Source,
) -> Result<CarryReport, TypedFailure>
where
    F: Fn(&[u8], &[u8]) -> Vec<u64>,
{
    carry(conn, from_binary, to_binary, scan, source, false)
}

/// Like [`carry_from_signatures`], but leaves alone every signature `to_binary` already
/// has, so a carry nobody asked for never supersedes one made on the new binary itself.
pub fn carry_missing_signatures<F>(
    conn: &mut Connection,
    from_binary: &str,
    to_binary: &str,
    scan: F,
    source: &Source,
) -> Result<CarryReport, TypedFailure>
where
    F: Fn(&[u8], &[u8]) -> Vec<u64>,
{
    carry(conn, from_binary, to_binary, scan, source, true)
}

fn carry<F>(
    conn: &mut Connection,
    from_binary: &str,
    to_binary: &str,
    scan: F,
    source: &Source,
    keep_existing: bool,
) -> Result<CarryReport, TypedFailure>
where
    F: Fn(&[u8], &[u8]) -> Vec<u64>,
{
    if from_binary == to_binary {
        return Err(TypedFailure::new(
            "TargetHashSame",
            "the old and new binary hashes are the same",
            "pass the new binary path; carry runs when a patch changes the hash",
        ));
    }
    let facts: Vec<crate::facts::FactRecord> =
        projection::facts(conn, from_binary, Some("signature"))?;
    if facts.is_empty() {
        return Err(TypedFailure::new(
            "NoOldFacts",
            format!("no signatures are stored for binary {from_binary}"),
            "run `makingrest-wb static sig make` on the old binary first",
        ));
    }
    crate::facts::upsert_binary(
        conn,
        &BinaryRow {
            binary_id: to_binary.to_string(),
            path: String::new(),
            size: 0,
            arch: None,
            image_base: None,
            pe_timestamp: None,
            engine: None,
            anti_cheat: None,
            first_seen: makingrest_wbcore::error::now_ms(),
            updated_at: makingrest_wbcore::error::now_ms(),
        },
    )?;
    let mut report = CarryReport {
        from: from_binary.to_string(),
        to: to_binary.to_string(),
        ..CarryReport::default()
    };
    let existing = projection::facts(conn, to_binary, Some("signature"))?;
    for fact in &facts {
        if projection::is_withdrawn(fact)
            || (keep_existing && existing.iter().any(|f| f.key == fact.key))
        {
            continue;
        }
        let bytes = decode_hex(
            fact.value
                .get("bytes")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        let mask = decode_hex(fact.value.get("mask").and_then(Value::as_str).unwrap_or(""));
        if bytes.is_empty() || bytes.len() != mask.len() {
            report.missing.push(fact.key.clone());
            continue;
        }
        let old_rva = fact
            .value
            .get("anchor_rva")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let matches = scan(&bytes, &mask);
        match matches.len() {
            1 => {
                let new_rva = matches[0];
                let write = FactWrite {
                    binary_id: to_binary.to_string(),
                    kind: "signature".into(),
                    key: fact.key.clone(),
                    value: json!({
                        "bytes": fact.value.get("bytes").cloned().unwrap_or(Value::Null),
                        "mask": fact.value.get("mask").cloned().unwrap_or(Value::Null),
                        "module_hint": fact.value.get("module_hint").cloned().unwrap_or(Value::Null),
                        "anchor_rva": new_rva,
                        "carried_old_rva": old_rva,
                    }),
                    status: FactStatus::Inferred,
                    confidence: makingrest_wbcore::Confidence::Medium,
                    source: source.clone(),
                    evidence: Some(format!("carried_from:{from_binary}")),
                    carried_from: Some(from_binary.to_string()),
                };
                crate::facts::record_fact(conn, &write)?;
                report.carried.push(CarriedFact {
                    key: fact.key.clone(),
                    old_rva,
                    new_rva,
                    source_old: fact
                        .sources
                        .first()
                        .map(|s| format!("{}@{}", s.tool, s.version)),
                });
            }
            // There is no stored fact to mark.
            0 if projection::is_shared(fact) => report.missing.push(fact.key.clone()),
            0 => {
                crate::facts::mark_stale(
                    conn,
                    fact.id,
                    &format!("signature no longer matches binary {to_binary}"),
                )?;
                report.missing.push(fact.key.clone());
                report.stale.push(fact.key.clone());
            }
            _ => {
                report
                    .ambiguous
                    .push(format!("{} ({} matches)", fact.key, matches.len()));
            }
        }
    }
    report.visual_roles = crate::visual::carry_roles(conn, from_binary, to_binary, source)?;
    Ok(report)
}

pub(crate) fn decode_hex(text: &str) -> Vec<u8> {
    makingrest_wbcore::ids::unhex(text).unwrap_or_default()
}

/// Compares two normalized dump models (class name -> fields with offset/type/size).
pub fn diff_structs(old: &Value, new: &Value) -> Result<DumpDiff, TypedFailure> {
    let old_classes = old
        .get("classes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let new_classes = new
        .get("classes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut diff = DumpDiff::default();
    for old_class in &old_classes {
        let name = old_class.get("name").and_then(Value::as_str).unwrap_or("");
        let Some(new_class) = new_classes
            .iter()
            .find(|c| c.get("name").and_then(Value::as_str) == Some(name))
        else {
            diff.classes_removed.push(name.to_string());
            continue;
        };
        let old_fields = old_class
            .get("fields")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let new_fields = new_class
            .get("fields")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for field in &old_fields {
            let fname = field.get("name").and_then(Value::as_str).unwrap_or("");
            let Some(nf) = new_fields
                .iter()
                .find(|f| f.get("name").and_then(Value::as_str) == Some(fname))
            else {
                diff.fields_removed.push(format!("{name}::{fname}"));
                continue;
            };
            let old_offset = field.get("offset").and_then(Value::as_u64);
            let new_offset = nf.get("offset").and_then(Value::as_u64);
            let old_ty = field.get("ty").and_then(Value::as_str).unwrap_or("");
            let new_ty = nf.get("ty").and_then(Value::as_str).unwrap_or("");
            let old_size = field.get("size").and_then(Value::as_u64);
            let new_size = nf.get("size").and_then(Value::as_u64);
            if old_offset != new_offset || old_ty != new_ty || old_size != new_size {
                diff.changed.push(FieldChange {
                    field: format!("{name}::{fname}"),
                    old_offset,
                    new_offset,
                    old_ty: old_ty.to_string(),
                    new_ty: new_ty.to_string(),
                    old_size,
                    new_size,
                    type_changed: old_ty != new_ty || old_size != new_size,
                });
            }
        }
    }
    for new_class in &new_classes {
        let name = new_class.get("name").and_then(Value::as_str).unwrap_or("");
        if !old_classes
            .iter()
            .any(|c| c.get("name").and_then(Value::as_str) == Some(name))
        {
            diff.classes_added.push(name.to_string());
        }
    }
    Ok(diff)
}

/// Result of comparing two engine dump models.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DumpDiff {
    pub classes_added: Vec<String>,
    pub classes_removed: Vec<String>,
    pub changed: Vec<FieldChange>,
    pub fields_removed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldChange {
    pub field: String,
    pub old_offset: Option<u64>,
    pub new_offset: Option<u64>,
    pub old_ty: String,
    pub new_ty: String,
    pub old_size: Option<u64>,
    pub new_size: Option<u64>,
    pub type_changed: bool,
}

/// Convenience: find an old fact's current value in `conn`.
pub fn old_signature(
    conn: &Connection,
    binary_id: &str,
    key: &str,
) -> Result<Option<crate::facts::FactRecord>, TypedFailure> {
    find_fact(conn, binary_id, "signature", key)
}
