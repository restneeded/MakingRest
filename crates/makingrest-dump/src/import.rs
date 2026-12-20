//! Import a dump file and write its fields into the binary DB.

use crate::adapters;
use crate::model::EngineModel;
use makingrest_bindb::{BinaryDb, FactWrite};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, FactStatus, Source, TypedFailure, WbResult};
use serde_json::json;
use std::path::Path;

/// Imports a dump file, choosing an adapter from the name and content.
pub fn import_file(path: &Path) -> WbResult<EngineModel> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        TypedFailure::new(
            "DumpImportInvalid",
            format!("could not read {}: {e}", path.display()),
            "pass a JSON or text dump produced by a bundled engine dumper",
        )
    })?;
    adapters::detect(path, &text)
}

/// Parses JSON (canonical or Zircon shape).
pub fn import_json(text: &str) -> WbResult<EngineModel> {
    adapters::generic::parse_json(text)
}

/// Parses text (Il2CppDumper dump.cs, Mono, or simple layout text).
pub fn import_text(text: &str) -> WbResult<EngineModel> {
    adapters::generic::parse_text(text)
}

/// Writes every class/field as a `field` fact with `Source::StaticTool` provenance.
/// A conflicting inferred layout does not replace a confirmed layout in the current view;
/// both revisions remain visible through `explain`.
pub fn apply_to_db(
    db: &mut BinaryDb,
    binary_id: &str,
    model: &EngineModel,
    run_id: Option<&str>,
) -> WbResult<usize> {
    let (tool, version) = split_source(&model.source);
    let mut count = 0usize;
    for class in &model.classes {
        for field in &class.fields {
            let mut source = Source::new(tool.clone(), version.clone(), Provenance::Reflection);
            if let Some(run) = run_id {
                source = source.with_run(run);
            }
            let write = FactWrite {
                binary_id: binary_id.to_string(),
                kind: "field".into(),
                key: format!("{}::{}", class.name, field.name),
                value: json!({
                    "offset": field.offset,
                    "ty": field.ty,
                    "size": field.size,
                    "access": field.access,
                    "static_address": field.static_address,
                    "class": class.name,
                    "field": field.name,
                }),
                status: if matches!(field.confidence, Confidence::Low) {
                    FactStatus::Inferred
                } else {
                    FactStatus::Observed
                },
                confidence: if matches!(field.confidence, Confidence::Low) {
                    Confidence::Low
                } else {
                    Confidence::Medium
                },
                source,
                evidence: Some(format!("dump:{}", model.engine.as_str())),
                carried_from: None,
            };
            db.record_fact(&write)?;
            count += 1;
        }
    }
    Ok(count)
}

fn split_source(source: &str) -> (String, String) {
    match source.rsplit_once('@') {
        Some((tool, version)) => (tool.to_string(), version.to_string()),
        None => (source.to_string(), "unknown".to_string()),
    }
}
