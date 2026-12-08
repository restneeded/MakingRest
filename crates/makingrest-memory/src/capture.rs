//! Writing failures down as they happen, and tying fixes back to them.

use crate::fingerprint::error_signature;
use crate::{
    Evidence, Fingerprint, FixOutcome, MemoryError, MemoryRecord, MemoryStore, Origin, PlatformTag,
    PredictionOutcome, Query, RecordBody, RecordId, RecordKind, RecordMeta, RecordStatus, Scope,
    Source, redact,
};

/// One thing the agent tried. `key` identifies the exact action (a hash of the tool and
/// its arguments) so the runtime can refuse an identical repeat. It is missing for
/// attempts written by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub key: Option<String>,
    pub description: String,
}

/// Stores attempts in a record's `attempted_fix` field, one per line, as
/// `[<key>] <description>`.
pub fn format_attempts(attempts: &[Attempt]) -> String {
    attempts
        .iter()
        .map(|a| match &a.key {
            Some(key) => format!("[{key}] {}", a.description),
            None => a.description.clone(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Reads attempts back from an `attempted_fix` field written by `format_attempts`. Lines
/// without a key are kept as plain descriptions.
pub fn parse_attempts(text: &str) -> Vec<Attempt> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let keyed = line.strip_prefix('[').and_then(|rest| {
                let (key, description) = rest.split_once("] ")?;
                let is_key = !key.is_empty() && key.chars().all(|c| c.is_ascii_hexdigit());
                is_key.then(|| Attempt {
                    key: Some(key.to_string()),
                    description: description.to_string(),
                })
            });
            keyed.unwrap_or_else(|| Attempt {
                key: None,
                description: line.to_string(),
            })
        })
        .collect()
}

/// A failure the runtime just observed. Text fields are raw here and are redacted before
/// they are stored.
#[derive(Debug, Clone)]
pub struct FailureCapture {
    pub scope: Scope,
    pub platform: PlatformTag,
    pub fingerprint: Fingerprint,
    /// What the agent was doing, such as `shell: cargo test`.
    pub context: String,
    pub error: String,
    pub note: String,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Captured {
    /// A new failure record.
    New(RecordId),
    /// An active record for the same failure already existed. It got the new evidence.
    Repeat(RecordId),
}

impl Captured {
    pub fn id(self) -> RecordId {
        match self {
            Captured::New(id) | Captured::Repeat(id) => id,
        }
    }
}

/// Records a failure in the same step that observed it.
///
/// If an active failure with the same fingerprint, scope, and platform exists, the new
/// evidence goes onto it and it counts as a confirmed prediction: memory said this fails,
/// and it did. When the caller already confirmed that record through a cross check for
/// this same event, list it in `already_checked` so it is not counted twice. Otherwise a
/// new record is written at the starting confidence with its outcome set to untried.
pub fn capture_failure<S: MemoryStore + ?Sized>(
    store: &mut S,
    capture: FailureCapture,
    already_checked: &[RecordId],
) -> Result<Captured, MemoryError> {
    let query = Query {
        fingerprint: Some(capture.fingerprint.clone()),
        scope: Some(capture.scope.clone()),
        platform: Some(capture.platform),
        kinds: vec![RecordKind::Failure],
        max_tokens: usize::MAX,
        ..Query::default()
    };
    let existing = store.query(&query)?.into_iter().find(|record| {
        record.status == RecordStatus::Active
            && record.body.scope == capture.scope
            && record.body.fingerprint.as_ref() == Some(&capture.fingerprint)
            && record.body.applies_on(capture.platform)
    });
    if let Some(record) = existing {
        if already_checked.contains(&record.id) {
            store.add_evidence(record.id, capture.evidence)?;
        } else {
            store.report_prediction(record.id, PredictionOutcome::Confirmed, capture.evidence)?;
        }
        return Ok(Captured::Repeat(record.id));
    }
    let origin = if capture.fingerprint.as_str().contains(":no-effect:") {
        Origin::NoEffect
    } else {
        Origin::RuntimeFailure
    };
    let body = RecordBody {
        kind: RecordKind::Failure,
        source: Source::Runtime,
        scope: capture.scope,
        platforms: vec![capture.platform],
        fingerprint: Some(capture.fingerprint),
        context: redact(&capture.context).as_str().to_string(),
        error: Some(redact(&capture.error)),
        note: redact(&capture.note).as_str().to_string(),
        attempted_fix: None,
        outcome: FixOutcome::Untried,
        evidence: capture.evidence,
        linked: vec![],
        meta: RecordMeta::new(origin),
    };
    Ok(Captured::New(store.record(body)?))
}

/// Writes the lesson that follows a fix: in the situation of `failure`, these attempts
/// made it pass. The lesson carries the failure's fingerprint, so the next time the same
/// failure shows up it is an exact match, and it links back to the failure.
pub fn write_lesson<S: MemoryStore + ?Sized>(
    store: &mut S,
    failure: &MemoryRecord,
    worked: &[Attempt],
    evidence: Vec<Evidence>,
) -> Result<RecordId, MemoryError> {
    let error = failure
        .body
        .error
        .as_ref()
        .map(|e| {
            error_signature(e.as_str())
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let error: String = error.chars().take(160).collect();
    let steps: Vec<&str> = worked.iter().map(|a| a.description.as_str()).collect();
    let note = format!(
        "When `{}` fails with \"{error}\", this worked: {}.",
        failure.body.context,
        steps.join("; ")
    );
    let body = RecordBody {
        kind: RecordKind::Lesson,
        source: Source::Runtime,
        scope: failure.body.scope.clone(),
        platforms: failure.body.platforms.clone(),
        fingerprint: failure.body.fingerprint.clone(),
        context: failure.body.context.clone(),
        error: None,
        note: redact(&note).as_str().to_string(),
        attempted_fix: Some(redact(&format_attempts(worked)).as_str().to_string()),
        outcome: FixOutcome::Worked,
        evidence,
        linked: vec![failure.id],
        meta: RecordMeta::new(Origin::WinFix),
    };
    store.record(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempts_round_trip() {
        let attempts = vec![
            Attempt {
                key: Some("0a1b2c".into()),
                description: "edit_file src/lib.rs".into(),
            },
            Attempt {
                key: None,
                description: "asked a person".into(),
            },
        ];
        let text = format_attempts(&attempts);
        assert_eq!(text, "[0a1b2c] edit_file src/lib.rs\nasked a person");
        assert_eq!(parse_attempts(&text), attempts);
        assert_eq!(parse_attempts("[not hex] x")[0].description, "[not hex] x");
    }
}
