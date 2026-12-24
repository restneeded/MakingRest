//! The one shape a tool's own errors come back in: `{ok, code, message, fix, retryable}`,
//! as the workbench helper prints its errors.
//!
//! A command that ran and exited with a code other than 0 is a result, not an error of the
//! tool, and keeps its plain `exit code N` text.

use crate::ToolResult;
use serde_json::{Map, Value};

/// Why a tool could not do what it was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolFailure {
    /// Stable and machine readable, such as `JobNotFound`.
    code: &'static str,
    message: String,
    fix: String,
    /// Whether making the same call again, unchanged, is safe and may work.
    retryable: bool,
    /// What the call did produce, under names of its own beside the envelope's.
    results: Vec<(&'static str, String)>,
}

impl ToolFailure {
    /// A failure that the same call would meet again.
    pub(crate) fn new(
        code: &'static str,
        message: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            fix: fix.into(),
            retryable: false,
            results: Vec::new(),
        }
    }

    /// An argument that is missing or cannot be used.
    pub(crate) fn invalid_argument(message: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::new("InvalidArgument", message, fix)
    }

    pub(crate) fn retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = message.into();
        self
    }

    pub(crate) fn with_fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = fix.into();
        self
    }

    /// Keeps `text` under `name`, unless it is empty.
    pub(crate) fn with_result(mut self, name: &'static str, text: String) -> Self {
        if !text.is_empty() {
            self.results.push((name, text));
        }
        self
    }
}

impl From<ToolFailure> for ToolResult {
    fn from(failure: ToolFailure) -> Self {
        let mut out: Map<String, Value> = failure
            .results
            .into_iter()
            .map(|(name, text)| (name.to_string(), text.into()))
            .collect();
        out.insert("ok".into(), false.into());
        out.insert("code".into(), failure.code.into());
        out.insert("message".into(), failure.message.into());
        out.insert("fix".into(), failure.fix.into());
        out.insert("retryable".into(), failure.retryable.into());
        ToolResult::error(Value::Object(out).to_string())
    }
}

/// Checks of tool errors, with the validator the workbench's own errors are held to.
#[cfg(test)]
pub(crate) mod check {
    use super::*;
    use crate::envelope_check::{assert_error, assert_failed_result};

    #[track_caller]
    fn parse(result: &ToolResult, code: &str, retryable: bool) -> Value {
        assert!(!result.ok, "{}", result.content);
        let value: Value = serde_json::from_str(&result.content)
            .unwrap_or_else(|e| panic!("not an envelope ({e}): {}", result.content));
        assert_eq!(value["code"], code, "{value}");
        assert_eq!(value["retryable"], retryable, "{value}");
        value
    }

    /// `result` is an envelope with `code` and nothing beside it.
    #[track_caller]
    pub(crate) fn error(result: &ToolResult, code: &str, retryable: bool) -> Value {
        let value = parse(result, code, retryable);
        assert_error(&value);
        value
    }

    /// `result` is an envelope with `code`, and may carry what the call produced.
    #[track_caller]
    pub(crate) fn error_with_results(result: &ToolResult, code: &str, retryable: bool) -> Value {
        let value = parse(result, code, retryable);
        assert_failed_result(&value);
        value
    }

    #[test]
    fn a_failure_is_a_valid_envelope_and_results_never_replace_its_fields() {
        let plain = ToolFailure::invalid_argument("`x` is \"odd\"\nhere", "leave it out");
        let value = error(&plain.clone().into(), "InvalidArgument", false);
        assert_eq!(value["message"], "`x` is \"odd\"\nhere");
        let more = plain
            .retryable(true)
            .with_result("stdout", "partial".into())
            .with_result("stderr", String::new())
            .with_result("code", "other".into());
        let value = error_with_results(&more.into(), "InvalidArgument", true);
        assert_eq!(value["stdout"], "partial");
        assert!(value.get("stderr").is_none());
    }
}
