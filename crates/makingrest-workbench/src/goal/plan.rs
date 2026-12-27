//! Builds ranked field candidates from stored field facts and goal bindings.

use crate::goal::rank;
use makingrest_bindb::{BinaryDb, FactRecord};
use makingrest_wbcore::address::AddressRef;
use makingrest_wbcore::{FactStatus, WbResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldCandidate {
    pub class: String,
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ty: Option<String>,
    pub bound: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub address: Vec<AddressRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    pub score: f64,
    pub status: FactStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub fn candidates(
    db: &BinaryDb,
    binary_id: &str,
    goal: &str,
    max: usize,
    deltas: &HashMap<AddressRef, i64>,
) -> WbResult<Vec<FieldCandidate>> {
    let fields = db.facts_of_kind(binary_id, "field")?;
    let bindings = db.facts_of_kind(binary_id, "binding")?;
    let mut binding_map: HashMap<String, FactRecord> = HashMap::new();
    // A visual role only names another fact, which is a candidate itself.
    for b in bindings
        .into_iter()
        .filter(|b| !makingrest_bindb::visual::is_role(b))
    {
        binding_map.insert(b.key.clone(), b);
    }
    let mut out: Vec<FieldCandidate> = Vec::new();
    let mut bound_keys = Vec::new();
    for fact in &fields {
        let (class, field) = split_key(&fact.key);
        let offset = fact.value.get("offset").and_then(Value::as_u64);
        let ty = fact
            .value
            .get("ty")
            .and_then(Value::as_str)
            .map(str::to_string);
        let base = rank::score(goal, &class, &field, ty.as_deref().unwrap_or(""));
        let binding = binding_map.get(&fact.key);
        if binding.is_some() {
            bound_keys.push(fact.key.clone());
        }
        let mut addresses = Vec::new();
        let mut evidence = Vec::new();
        if let Some(b) = binding {
            if let Ok(a) = serde_json::from_value::<AddressRef>(b.value["address"].clone()) {
                addresses.push(a);
            }
            if let Some(items) = b.value.get("evidence").and_then(Value::as_array) {
                evidence = items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
            }
        }
        let delta = addresses.iter().find_map(|a| deltas.get(a).copied());
        if let Some(d) = delta {
            evidence.push(format!("snapshot-diff delta={d}"));
        }
        let status = binding.map(|b| b.status).unwrap_or(fact.status);
        out.push(FieldCandidate {
            class,
            field,
            offset,
            ty,
            bound: binding.is_some(),
            address: addresses,
            evidence,
            score: base
                + if binding.is_some() { 25.0 } else { 0.0 }
                + if delta.is_some() { 15.0 } else { 0.0 },
            status,
            source: fact
                .sources
                .first()
                .map(|s| format!("{}@{}", s.tool, s.version)),
            delta,
            reason: None,
        });
    }
    for (key, binding) in &binding_map {
        if bound_keys.contains(key) {
            continue;
        }
        let (class, field) = split_key(key);
        let ty = binding
            .value
            .get("ty")
            .and_then(Value::as_str)
            .map(str::to_string);
        let base = rank::score(goal, &class, &field, ty.as_deref().unwrap_or(""));
        let mut addresses = Vec::new();
        if let Ok(a) = serde_json::from_value::<AddressRef>(binding.value["address"].clone()) {
            addresses.push(a);
        }
        let mut evidence = binding
            .value
            .get("evidence")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_else(Vec::new);
        let delta = addresses.iter().find_map(|a| deltas.get(a).copied());
        if let Some(d) = delta {
            evidence.push(format!("snapshot-diff delta={d}"));
        }
        out.push(FieldCandidate {
            class,
            field,
            offset: binding.value.get("offset").and_then(Value::as_u64),
            ty,
            bound: true,
            address: addresses,
            evidence,
            score: base + 25.0 + if delta.is_some() { 15.0 } else { 0.0 },
            status: binding.status,
            source: binding
                .sources
                .first()
                .map(|s| format!("{}@{}", s.tool, s.version)),
            delta,
            reason: None,
        });
    }
    if rank::wants_numeric(goal) {
        // A small boost for numeric fields; ranking remains goal-token driven.
        for c in &mut out {
            if c.ty
                .as_deref()
                .is_some_and(|t| matches!(t, "f32" | "f64" | "u32" | "i32" | "u64" | "i64"))
            {
                c.score += 1.5;
            }
        }
    }
    out.sort_by(|a, b| {
        a.status
            .rank()
            .cmp(&b.status.rank())
            .then_with(|| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.class.cmp(&b.class))
            .then_with(|| a.field.cmp(&b.field))
    });
    out.truncate(max);
    Ok(out)
}

fn split_key(key: &str) -> (String, String) {
    match key.split_once("::") {
        Some((c, f)) => (c.to_string(), f.to_string()),
        None => (String::new(), key.to_string()),
    }
}
