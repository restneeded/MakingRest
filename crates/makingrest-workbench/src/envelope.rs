//! The one shape every workbench error is printed in: `{ok, code, message, fix, retryable}`.
//!
//! * A command that fails prints exactly these fields. When a memory provider could not be
//!   opened, `attempts` lists the stages it reached; the last one is the failure itself.
//! * A check that ran and failed (`verify number`, `payload verify-all`, one field of
//!   `mem struct`) keeps its own result fields beside them.
//! * A probe that failed inside a successful report is a whole envelope under its own key,
//!   such as `failure`.
//!
//! A search that matched nothing is a result, not an error: it prints `ok: false` with
//! `empty: true`, has no `code`, and exits 0.

use clap::error::ErrorKind;
use makingrest_wbcore::{ProviderAttempt, TypedFailure};
use serde::Serialize;
use serde_json::{Value, json};

const UNKNOWN_CODE: &str = "WorkbenchError";
const UNKNOWN_FIX: &str = "read the message, correct the command, and run it again";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorEnvelope {
    /// Always false.
    ok: bool,
    /// Stable and machine readable, such as `ProcessNotFound`.
    pub code: String,
    pub message: String,
    pub fix: String,
    /// Whether running the same command again, unchanged, is safe and may work.
    pub retryable: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attempts: Vec<ProviderAttempt>,
}

impl ErrorEnvelope {
    /// The envelope with a failed check's own result fields beside it.
    pub fn with_result(&self, result: Value) -> Value {
        let mut out = json!(self);
        if let (Some(out), Value::Object(result)) = (out.as_object_mut(), result) {
            for (key, value) in result {
                out.entry(key).or_insert(value);
            }
        }
        out
    }
}

impl From<TypedFailure> for ErrorEnvelope {
    fn from(failure: TypedFailure) -> Self {
        let retryable = retryable(&failure);
        let TypedFailure {
            code,
            message,
            fix,
            attempts,
        } = failure;
        // The Cheat Engine bridge and the agent send their own codes, so those are checked.
        let (code, message) = if is_code(&code) {
            (code, message)
        } else {
            (UNKNOWN_CODE.into(), format!("{code}: {message}"))
        };
        let or = |text: String, fallback: &str| {
            if text.trim().is_empty() {
                fallback.to_string()
            } else {
                text
            }
        };
        Self {
            ok: false,
            message: or(message, &code),
            code,
            fix: or(fix, UNKNOWN_FIX),
            retryable,
            attempts,
        }
    }
}

fn is_code(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_uppercase())
        && text.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Transient trouble only. A failure that needs a different argument, a repair, or a look
/// at what already happened (`DeliveredUnknown`) is not retryable, and neither is a code
/// this list does not know.
fn retryable(failure: &TypedFailure) -> bool {
    match failure.code.as_str() {
        "Timeout"
        | "AgentConnectionFailed"
        | "AgentConnectionPoisoned"
        | "AgentHandshakeFailed"
        | "PairExpired"
        | "PairTimedOut"
        | "ProcessListFailed"
        | "StagingHashMismatch"
        | "StagingSizeMismatch" => true,
        // The same code covers an endpoint that can never work.
        "AgentUnreachable" => !failure.message.contains("is not a host and port"),
        // Another process held the binary DB for longer than the busy timeout.
        "DbError" | "DbOpenFailed" | "DbSchemaFailed" => failure.message.contains("is locked"),
        _ => false,
    }
}

/// A command line clap refused, as a typed failure.
pub fn usage_failure(error: &clap::Error) -> TypedFailure {
    let text = error.to_string();
    let usage = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("Usage: "));
    let message = match error.kind() {
        // Clap's text is the help page here, which lists the commands to pick from.
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            format!("the command is incomplete\n{}", text.trim())
        }
        _ => {
            let end = ["\n\nUsage:", "\n\nFor more information"]
                .iter()
                .filter_map(|mark| text.find(mark))
                .min()
                .unwrap_or(text.len());
            let said = text[..end].split_whitespace().collect::<Vec<_>>().join(" ");
            said.strip_prefix("error: ").unwrap_or(&said).to_string()
        }
    };
    let fix = match usage {
        Some(usage) => format!("use `{usage}`; add --help to list every option"),
        None => "correct the argument; add --help to list every option".into(),
    };
    TypedFailure::invalid_argument(message, fix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope_check::{assert_error, assert_failed_result};

    fn envelope(code: &str, message: &str, fix: &str) -> Value {
        json!(ErrorEnvelope::from(TypedFailure::new(code, message, fix)))
    }

    #[test]
    fn every_failure_becomes_a_valid_envelope() {
        for (code, message, fix) in [
            ("ProcessNotFound", "no process with pid 1", "check the pid"),
            ("CeError", "", ""),
            ("", "no code", "x"),
            ("lua error 3", "bad script", "fix it"),
        ] {
            assert_error(&envelope(code, message, fix));
        }
        let odd = envelope("lua error 3", "bad script", "fix it");
        assert_eq!(odd["code"], UNKNOWN_CODE);
        assert_eq!(odd["message"], "lua error 3: bad script");
    }

    #[test]
    fn only_transient_failures_are_retryable() {
        let retryable = |code, message| envelope(code, message, "x")["retryable"] == true;
        for code in ["Timeout", "AgentConnectionFailed", "ProcessListFailed"] {
            assert!(retryable(code, "m"), "{code}");
        }
        for code in [
            "InvalidArgument",
            "DeliveredUnknown",
            "ResponseMismatch",
            "CeUnavailable",
            "VerifyFailed",
            "SomethingNew",
        ] {
            assert!(!retryable(code, "m"), "{code}");
        }
        assert!(retryable("AgentUnreachable", "could not connect"));
        assert!(!retryable(
            "AgentUnreachable",
            "endpoint `x` is not a host and port: bad"
        ));
        assert!(retryable("DbError", "write failed: database is locked"));
        assert!(!retryable("DbError", "write failed: disk image malformed"));
    }

    #[test]
    fn result_fields_never_replace_envelope_fields() {
        let failure = ErrorEnvelope::from(TypedFailure::new("VerifyFailed", "m", "f"));
        let report = failure.with_result(json!({"ok": true, "code": "x", "passed": false}));
        assert_failed_result(&report);
        assert_eq!(report["code"], "VerifyFailed");
        assert_eq!(report["passed"], false);
    }
}
