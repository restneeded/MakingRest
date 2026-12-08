//! Memory as plain markdown a person can read, diff, and commit, and the way back in.
//! One section per topic, one level three heading per note, and its fields as a list
//! below it. See "Settings, UI, and CLI" in docs/memory-v2.md.

use crate::ckey::canonical_key;
use crate::reflect::looks_like_directive;
use crate::scan::sha;
use crate::sqlite::project_id_of;
use crate::tidy::{ACTION_CHARS, TRIGGER_CHARS, WHY_CHARS, cut_to};
use crate::{
    Confidence, FixOutcome, MemoryError, MemoryRecord, Origin, RecordBody, RecordId, RecordKind,
    RecordMeta, RecordStatus, Scope, Source, SqliteStore, Topic, redact,
};

/// The first line of an export, which import looks for.
pub const EXPORT_TITLE: &str = "# MakingRest memory";
/// The section for notes with no topic.
const NO_TOPIC: &str = "other";

/// What an import did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImportReport {
    pub added: Vec<RecordId>,
    /// Notes already in memory with the same scope and canonical key.
    pub duplicates: usize,
    /// Notes a person deleted or purged earlier.
    pub tombstoned: usize,
    /// Notes refused because they read as instructions, or had no text or a bad field.
    pub refused: Vec<String>,
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn topic_name(record: &MemoryRecord) -> &'static str {
    record.body.meta.topic.map_or(NO_TOPIC, Topic::as_str)
}

/// Renders records as markdown, one section per topic in a fixed order.
pub fn export_markdown(records: &[MemoryRecord], label: &str) -> String {
    let mut out = format!(
        "{EXPORT_TITLE}\n\nExported from {label}. One section per topic. Each note is a level three heading with its fields below it. Edit the text freely and keep the field names. `makingrest memory import` reads this file back.\n"
    );
    let mut topics: Vec<&str> = Topic::ALL.iter().map(|t| t.as_str()).collect();
    topics.push(NO_TOPIC);
    for topic in topics {
        let mut in_topic: Vec<&MemoryRecord> =
            records.iter().filter(|r| topic_name(r) == topic).collect();
        if in_topic.is_empty() {
            continue;
        }
        in_topic.sort_by_key(|r| r.id.0);
        out.push_str(&format!("\n## {topic}\n"));
        for r in in_topic {
            let b = &r.body;
            out.push_str(&format!("\n### m{} {}\n", r.id.0, b.kind));
            out.push_str(&format!("- scope: {}\n", b.scope.to_db()));
            out.push_str(&format!("- confidence: {:.2}\n", r.confidence.value()));
            if r.pinned {
                out.push_str("- pinned: yes\n");
            }
            if let Some(slot) = &b.meta.slot {
                out.push_str(&format!("- slot: {}\n", one_line(slot)));
            }
            if !b.meta.paths.is_empty() {
                out.push_str(&format!("- paths: {}\n", b.meta.paths.join(", ")));
            }
            if !b.context.trim().is_empty() {
                out.push_str(&format!("- when: {}\n", one_line(&b.context)));
            }
            out.push_str(&format!("- note: {}\n", one_line(&b.note)));
            if let Some(why) = &b.meta.why {
                out.push_str(&format!("- why: {}\n", one_line(why)));
            }
        }
    }
    out
}

/// One note as read from a file.
#[derive(Debug, Default)]
struct Parsed {
    heading: String,
    kind: Option<RecordKind>,
    topic: Option<Topic>,
    scope: Option<Scope>,
    confidence: Option<f32>,
    pinned: bool,
    slot: Option<String>,
    paths: Vec<String>,
    when: String,
    note: String,
    why: Option<String>,
    bad: Option<String>,
}

fn parse(text: &str) -> Result<Vec<Parsed>, MemoryError> {
    if !text.trim_start().starts_with(EXPORT_TITLE) {
        return Err(MemoryError::Backend(format!(
            "this is not a memory export: it should start with `{EXPORT_TITLE}`"
        )));
    }
    let mut notes = Vec::new();
    let mut topic: Option<Topic> = None;
    let mut current: Option<Parsed> = None;
    for line in text.lines() {
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix("### ") {
            notes.extend(current.take());
            let kind = rest.split_whitespace().nth(1).and_then(RecordKind::parse);
            current = Some(Parsed {
                heading: rest.to_string(),
                kind,
                topic,
                ..Parsed::default()
            });
        } else if let Some(rest) = line.strip_prefix("## ") {
            notes.extend(current.take());
            topic = Topic::parse(rest.trim());
        } else if let (Some(note), Some(field)) = (current.as_mut(), line.strip_prefix("- ")) {
            let Some((key, value)) = field.split_once(':') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "scope" => match Scope::from_db(value) {
                    Some(scope) => note.scope = Some(scope),
                    None => note.bad = Some(format!("scope `{value}`")),
                },
                "confidence" => match value.parse::<f32>() {
                    Ok(c) if (0.0..=1.0).contains(&c) => note.confidence = Some(c),
                    _ => note.bad = Some(format!("confidence `{value}`")),
                },
                "pinned" => note.pinned = value.eq_ignore_ascii_case("yes"),
                "slot" => note.slot = Some(value.to_string()).filter(|s| !s.is_empty()),
                "paths" => {
                    note.paths = value
                        .split(',')
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .map(str::to_string)
                        .collect();
                }
                "when" => note.when = value.to_string(),
                "note" => note.note = value.to_string(),
                "why" => note.why = Some(value.to_string()).filter(|s| !s.is_empty()),
                _ => {}
            }
        }
    }
    notes.extend(current);
    Ok(notes)
}

impl SqliteStore {
    /// Every live record, or only those of one project, as markdown.
    pub fn export(&self, project_id: Option<&str>, label: &str) -> Result<String, MemoryError> {
        let records: Vec<MemoryRecord> = self
            .all(false)?
            .into_iter()
            .filter(|r| matches!(r.status, RecordStatus::Active | RecordStatus::Flagged))
            .filter(|r| project_id.is_none() || r.project_id.as_deref() == project_id)
            .collect();
        Ok(export_markdown(&records, label))
    }

    /// Reads an export back. Each note is redacted and cut to the length caps like any
    /// other write, marked as imported by a person, and kept at the confidence the file
    /// gives (0.8 if none). Notes already in memory, notes that were deleted, and notes
    /// that read as instructions are skipped. `source` names the file, so a later change
    /// to it can be noticed.
    pub fn import(
        &mut self,
        text: &str,
        source: Option<&str>,
    ) -> Result<ImportReport, MemoryError> {
        let mut report = ImportReport::default();
        for note in parse(text)? {
            if let Some(bad) = &note.bad {
                report.refused.push(format!("{}: bad {bad}", note.heading));
                continue;
            }
            let (Some(kind), Some(scope)) = (note.kind, note.scope.clone()) else {
                report
                    .refused
                    .push(format!("{}: needs a kind and a scope", note.heading));
                continue;
            };
            let trigger = cut_to(redact(&note.when).as_str(), TRIGGER_CHARS);
            let action = cut_to(redact(&note.note).as_str(), ACTION_CHARS);
            if action.is_empty() {
                report
                    .refused
                    .push(format!("{}: no note text", note.heading));
                continue;
            }
            if looks_like_directive(&trigger) || looks_like_directive(&action) {
                report
                    .refused
                    .push(format!("{}: reads as an instruction", note.heading));
                continue;
            }
            let ckey = canonical_key(&trigger, &action);
            let project = project_id_of(&scope);
            if self.is_tombstoned(project, &ckey)? {
                report.tombstoned += 1;
                continue;
            }
            if self.live_with_key(&scope, &ckey)? {
                report.duplicates += 1;
                continue;
            }
            let mut meta = RecordMeta::new(Origin::Import);
            meta.topic = note.topic;
            meta.slot = note.slot;
            meta.paths = note.paths;
            meta.why = note.why.map(|w| cut_to(redact(&w).as_str(), WHY_CHARS));
            let id = self.record_with_confidence(
                RecordBody {
                    kind,
                    source: Source::Human,
                    scope,
                    platforms: vec![],
                    fingerprint: None,
                    context: trigger,
                    error: None,
                    note: action,
                    attempted_fix: None,
                    outcome: FixOutcome::Untried,
                    evidence: vec![],
                    linked: vec![],
                    meta,
                },
                Confidence::new(note.confidence.unwrap_or(Confidence::START_HUMAN)),
            )?;
            if note.pinned {
                self.set_pinned(id, true)?;
            }
            report.added.push(id);
        }
        if let Some(path) = source {
            self.set_meta(&format!("import_file:{path}"), &sha(text.as_bytes()))?;
        }
        Ok(report)
    }

    /// Files imported before whose text has changed or gone since, as (path, reason).
    pub fn changed_imports(&self) -> Result<Vec<(String, String)>, MemoryError> {
        let mut out = Vec::new();
        for (key, hash) in self.meta_with_prefix("import_file:")? {
            let path = key.trim_start_matches("import_file:").to_string();
            match std::fs::read(&path) {
                Ok(bytes) if sha(&bytes) == hash => {}
                Ok(_) => out.push((path, "changed since it was imported".to_string())),
                Err(_) => out.push((path, "is gone".to_string())),
            }
        }
        Ok(out)
    }

    fn live_with_key(&self, scope: &Scope, ckey: &str) -> Result<bool, MemoryError> {
        Ok(!self
            .ids(
                "SELECT id FROM records WHERE ckey = ?1 AND scope = ?2 AND status IN ('active', 'flagged') LIMIT 1",
                rusqlite::params![ckey, scope.to_db()],
            )?
            .is_empty())
    }
}
