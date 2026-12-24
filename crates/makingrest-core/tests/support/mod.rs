//! How scripted models answer the finish audit, the one request of a run that is made
//! outside its conversation.

#![allow(dead_code)]

use makingrest_core::finish_audit::AUDIT_MARK;
use serde_json::{Value, json};

/// The name of the rule `with_audit_rule` adds, to leave out of the rules a run fired.
pub const AUDIT_RULE: &str = "audit";

/// A reply that finds everything the goal asks for in the first check.
pub fn audit_passes() -> Value {
    let entries: Vec<Value> = (1..=6)
        .map(|id| json!({"id": id, "met": true, "evidence": ["C1"]}))
        .collect();
    json!({"text": json!({"requirements": entries, "missing": []}).to_string()})
}

/// `rules` for a `ReactiveModel`, with one first that passes every audit.
pub fn with_audit_rule(rules: &str) -> String {
    let mut list: Vec<Value> = serde_json::from_str(rules).unwrap();
    let mut rule = audit_passes();
    rule["name"] = json!(AUDIT_RULE);
    rule["when"] = json!([AUDIT_MARK]);
    rule["once"] = json!(false);
    list.insert(0, rule);
    serde_json::to_string(&list).unwrap()
}
