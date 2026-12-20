//! Zircon dump adapter. Zircon's JSON carries classes with fields; this parser accepts
//! the normalized shape and the common `Classes`/`Structs` and field key variants.

use crate::adapters::generic;
use crate::model::EngineModel;
use makingrest_wbcore::{TypedFailure, WbResult};

pub const TOOL: &str = "zircon";
pub const VERSION: &str = "0.10.0";

/// Parses Zircon's run output. If it emits a metadata wrapper with `result` or `dump`,
/// the inner object is used.
pub fn parse(text: &str) -> WbResult<EngineModel> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| {
        TypedFailure::new(
            "DumpImportInvalid",
            format!("Zircon dump is not valid JSON: {e}"),
            "run `zircon dump --pid <pid> --script --defaults -o dump.json` and import that file",
        )
    })?;
    let inner = value
        .get("dump")
        .or_else(|| value.get("result"))
        .cloned()
        .unwrap_or(value);
    let mut model = generic::parse_json(&inner.to_string()).or_else(|_| {
        // A top-level array of classes is also accepted.
        let wrapped = serde_json::json!({ "classes": inner });
        generic::parse_json(&wrapped.to_string())
    })?;
    if model.source == "dump-import@1" {
        model.source = format!("{TOOL}@{VERSION}");
    }
    Ok(model)
}
