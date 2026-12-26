//! Zircon dump adapter. Zircon's JSON carries classes with fields; this parser accepts
//! the normalized shape and the common `Classes`/`Structs` and field key variants, and the
//! classes and functions of the `packages` that Zircon 0.10.0 writes for Unreal.

use crate::adapters::generic;
use crate::model::EngineModel;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::collections::HashMap;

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
    if let Some(classes) = package_classes(&inner) {
        let source = format!("{TOOL}@{VERSION}");
        let flat = json!({ "engine": "unreal", "source": source, "classes": classes });
        return generic::parse_json(&flat.to_string());
    }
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

/// The classes in `packages[].classes[]` of an Unreal dump in the normalized shape, or none
/// for any other layout. Only names, parents, sizes and functions are taken from it.
fn package_classes(dump: &Value) -> Option<Vec<Value>> {
    let packages = dump.get("packages")?.as_array()?;
    // Zircon leaves the runtime out when it is Unreal.
    let runtime = dump.pointer("/header/runtime").and_then(Value::as_str);
    if runtime.is_some_and(|runtime| runtime != "unreal") {
        return None;
    }
    let list = |value: &Value, key: &str| {
        let items = value.get(key).and_then(Value::as_array);
        items.cloned().unwrap_or_default()
    };
    let classes: Vec<Value> = packages
        .iter()
        .flat_map(|package| list(package, "classes"))
        .collect();
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for name in classes.iter().filter_map(|class| class["name"].as_str()) {
        *uses.entry(name).or_default() += 1;
    }
    let normalized = classes.iter().map(|class| {
        // Classes of several packages with one name would overwrite each other's facts.
        let shared = class["name"].as_str().is_some_and(|name| uses[name] > 1);
        let name = class.get("path").filter(|_| shared);
        let functions = list(class, "functions");
        let methods = functions.iter().map(|function| {
            // Zircon leaves the address out when it has none.
            json!({ "name": function["name"], "rva": function["native_rva"] })
        });
        json!({
            "name": name.unwrap_or(&class["name"]),
            "parent": class["super"],
            "size": class["size"],
            "methods": methods.collect::<Vec<_>>(),
        })
    });
    Some(normalized.collect())
}
