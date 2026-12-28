//! The one validator for workbench errors, shared by the unit and the CLI tests.
#![allow(dead_code)]

use serde_json::Value;

const FIELDS: [&str; 5] = ["code", "fix", "message", "ok", "retryable"];

/// Why `value` does not carry a valid error envelope, if it does not.
fn problem(value: &Value) -> Option<String> {
    let text = |key: &str| value[key].as_str().filter(|t| !t.trim().is_empty());
    if value["ok"] != false {
        return Some("`ok` is not false".into());
    }
    let Some(code) = text("code") else {
        return Some("`code` is not text".into());
    };
    if !code.starts_with(|c: char| c.is_ascii_uppercase())
        || !code.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return Some(format!("`{code}` is not a stable code"));
    }
    for key in ["message", "fix"] {
        if text(key).is_none() {
            return Some(format!("`{key}` is not text"));
        }
    }
    if !value["retryable"].is_boolean() {
        return Some("`retryable` is not a boolean".into());
    }
    None
}

/// An error on its own: the five fields, and `attempts` when a provider could not be opened.
#[track_caller]
pub fn assert_error(value: &Value) {
    assert_failed_result(value);
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .filter(|key| *key != "attempts")
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, FIELDS, "{value}");
}

/// A check that failed: the five fields beside the check's own result.
#[track_caller]
pub fn assert_failed_result(value: &Value) {
    if let Some(problem) = problem(value) {
        panic!("{problem}: {value}");
    }
    assert_only_envelopes(value);
}

/// Every error anywhere in `value` is an envelope, and none has an older shape.
#[track_caller]
pub fn assert_only_envelopes(value: &Value) {
    if let Some(found) = other_shape(value) {
        panic!("{found} in {value}");
    }
}

fn other_shape(value: &Value) -> Option<String> {
    match value {
        Value::Object(fields) => {
            if fields.contains_key("error") {
                return Some("an `error` wrapper".into());
            }
            let error_like = fields.contains_key("code") && fields.contains_key("fix");
            if error_like && let Some(problem) = problem(value) {
                return Some(problem);
            }
            fields.values().find_map(other_shape)
        }
        Value::Array(items) => items.iter().find_map(other_shape),
        _ => None,
    }
}
