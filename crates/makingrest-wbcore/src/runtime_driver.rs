//! The built-in runtime drivers an external build spec can name in `driver`.
//!
//! The list is `payload/data/runtime-drivers.json`. It is compiled in, so a spec can be
//! checked before the payload is found.

use crate::error::{TypedFailure, WbResult};
use crate::menu::valid_slug;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The catalog schema this build reads.
pub const RUNTIME_DRIVER_SCHEMA: u32 = 1;

const BUILTIN: &str = include_str!("../../../payload/data/runtime-drivers.json");

/// One runtime driver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeDriver {
    /// The stable id a build spec names.
    pub id: String,
    pub name: String,
    /// An opaque adapter id. Nothing interprets it yet.
    pub adapter: String,
    /// Where the entry comes from, such as `builtin`.
    pub source: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    schema: u32,
    drivers: Vec<RuntimeDriver>,
}

/// The drivers this build ships.
pub fn builtin() -> WbResult<Vec<RuntimeDriver>> {
    parse(BUILTIN)
}

/// Parses and checks a catalog.
pub fn parse(text: &str) -> WbResult<Vec<RuntimeDriver>> {
    let catalog: Catalog =
        serde_json::from_str(text).map_err(|e| invalid(format!("not a valid catalog: {e}")))?;
    if catalog.schema != RUNTIME_DRIVER_SCHEMA {
        return Err(invalid(format!(
            "schema {} is not supported; this build supports schema {RUNTIME_DRIVER_SCHEMA}",
            catalog.schema
        )));
    }
    let mut seen = BTreeSet::new();
    for driver in &catalog.drivers {
        let id = driver.id.as_str();
        if !valid_slug(id) {
            return Err(invalid(format!("`{id}` is not a valid driver id")));
        }
        if !seen.insert(id) {
            return Err(invalid(format!("driver id `{id}` is listed twice")));
        }
        for (field, value) in [
            ("name", &driver.name),
            ("adapter", &driver.adapter),
            ("source", &driver.source),
        ] {
            if value.trim().is_empty() {
                return Err(invalid(format!("driver `{id}` has a blank {field}")));
            }
        }
    }
    Ok(catalog.drivers)
}

fn invalid(reason: String) -> TypedFailure {
    TypedFailure::new(
        "RuntimeDriverCatalogInvalid",
        format!("runtime driver catalog: {reason}"),
        "fix the runtime driver catalog; if it is the built-in one, report this as a bug",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn entry(id: &str) -> Value {
        json!({"id": id, "name": "Name", "adapter": "adapter", "source": "builtin"})
    }

    fn catalog(drivers: Value) -> Value {
        json!({"schema": 1, "drivers": drivers})
    }

    fn rejected(catalog: &Value, reason: &str) {
        let failure = parse(&catalog.to_string()).unwrap_err();
        assert_eq!(failure.code, "RuntimeDriverCatalogInvalid");
        let message = failure.to_string();
        assert!(message.contains(reason), "{reason}: {message}");
    }

    #[test]
    fn the_builtin_catalog_is_only_process() {
        assert_eq!(
            builtin().unwrap(),
            [RuntimeDriver {
                id: "process".into(),
                name: "Process".into(),
                adapter: "process".into(),
                source: "builtin".into(),
            }]
        );
    }

    #[test]
    fn other_schemas_are_rejected() {
        for schema in [0, 2] {
            rejected(
                &json!({"schema": schema, "drivers": [entry("a")]}),
                "supports schema 1",
            );
        }
        rejected(&json!({"drivers": []}), "missing field `schema`");
    }

    #[test]
    fn unknown_and_missing_fields_are_rejected() {
        let mut top = catalog(json!([entry("a")]));
        top["extra"] = json!(1);
        rejected(&top, "unknown field `extra`");

        let mut driver = entry("a");
        driver["extra"] = json!(1);
        rejected(&catalog(json!([driver])), "unknown field `extra`");

        for field in ["id", "name", "adapter", "source"] {
            let mut driver = entry("a");
            driver.as_object_mut().unwrap().remove(field);
            rejected(
                &catalog(json!([driver])),
                &format!("missing field `{field}`"),
            );
        }
    }

    #[test]
    fn invalid_and_duplicate_ids_are_rejected() {
        for id in ["", " ", "Process", "-a", "a b", "../a"] {
            rejected(&catalog(json!([entry(id)])), "not a valid driver id");
        }
        rejected(&catalog(json!([entry("a"), entry("a")])), "listed twice");
        let ids = parse(&catalog(json!([entry("a"), entry("b")])).to_string()).unwrap();
        assert_eq!(ids.len(), 2);
    }

    #[test]
    fn blank_metadata_is_rejected() {
        for field in ["name", "adapter", "source"] {
            for blank in ["", "  "] {
                let mut driver = entry("a");
                driver[field] = json!(blank);
                rejected(&catalog(json!([driver])), &format!("blank {field}"));
            }
        }
    }
}
