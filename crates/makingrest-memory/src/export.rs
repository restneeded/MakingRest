//! Memory as plain markdown a person can read, diff, and commit, and the way back in.
//! One section per topic, one level three heading per note, and its fields as a list
//! below it. See "Settings, UI, and CLI" in docs/memory-v2.md.

use crate::ckey::canonical_key;
use crate::reflect::looks_like_directive;
use crate::scan::sha;
use crate::sqlite::scope_id_of;
use crate::tidy::{ACTION_CHARS, GlobalText, TRIGGER_CHARS, WHY_CHARS, cut_to};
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
    /// that read as instructions are skipped. A global note is sanitized before it is cut,
    /// loses its paths, and is refused when nothing of it is left. `source` names the file, so a later change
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
            if note.note.is_empty() {
                report
                    .refused
                    .push(format!("{}: no note text", note.heading));
                continue;
            }
            let (trigger, action, why, paths) = if scope == Scope::Global {
                let names = self.project_names()?;
                let Some(text) =
                    GlobalText::from(&note.when, &note.note, note.why.as_deref(), &names)
                else {
                    report.refused.push(format!(
                        "{}: nothing is left of this global note without private details and project names",
                        note.heading
                    ));
                    continue;
                };
                (text.trigger, text.action, text.why, vec![])
            } else {
                (
                    cut_to(redact(&note.when).as_str(), TRIGGER_CHARS),
                    cut_to(redact(&note.note).as_str(), ACTION_CHARS),
                    note.why.map(|w| cut_to(redact(&w).as_str(), WHY_CHARS)),
                    note.paths,
                )
            };
            if looks_like_directive(&trigger) || looks_like_directive(&action) {
                report
                    .refused
                    .push(format!("{}: reads as an instruction", note.heading));
                continue;
            }
            let ckey = canonical_key(&trigger, &action);
            let project = scope_id_of(&scope);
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
            meta.paths = paths;
            meta.why = why;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn file(scope: &str, fields: &str) -> String {
        format!("{EXPORT_TITLE}\n\n## other\n\n### m1 lesson\n- scope: {scope}\n{fields}\n")
    }

    #[test]
    fn an_imported_global_note_is_sanitized_before_it_is_cut() {
        for private in ["10.20.30.43", "2001:db8::1", "/home/someone/secret_plan"] {
            for inside in 0..=private.len() {
                // Text that puts the cap `inside` characters into the private value.
                let around = |max: usize| {
                    let lead = "w".repeat(max - inside - 1);
                    (format!("{lead} {private} moved"), lead)
                };
                let (when, when_lead) = around(TRIGGER_CHARS);
                let (note, note_lead) = around(ACTION_CHARS);
                let (why, why_lead) = around(WHY_CHARS);
                let mut store = SqliteStore::in_memory().unwrap();
                let text = file(
                    "global",
                    &format!("- when: {when}\n- note: {note}\n- why: {why}"),
                );
                let report = store.import(&text, None).unwrap();
                assert_eq!(report.added.len(), 1, "{report:?}");
                let body = store.get(report.added[0]).unwrap().body;
                let what = format!("{private} cut at {inside}");
                let check = |stored: &str, lead: &str, max: usize| {
                    assert!(stored.chars().count() <= max, "{what}");
                    let tail = stored.strip_prefix(lead).expect(&what).trim();
                    assert!(
                        ["<ip> moved", "<path> moved"]
                            .iter()
                            .any(|whole| whole.starts_with(tail)),
                        "{what}: {stored}"
                    );
                };
                check(&body.context, &when_lead, TRIGGER_CHARS);
                check(&body.note, &note_lead, ACTION_CHARS);
                // A reason that names a path, or has the `::` of a module path, is dropped.
                match &body.meta.why {
                    Some(why) => check(why, &why_lead, WHY_CHARS),
                    None => assert!(private.contains(['/', ':']), "{what}"),
                }
            }
        }
    }

    #[test]
    fn a_global_import_keeps_useful_text_and_a_project_import_is_unchanged() {
        let fields = "- confidence: 0.70\n- pinned: yes\n- paths: src/secret_plan/**\n- when: uploading  from 10.20.30.41\n- note: retry the upload to 10.20.30.40 once\n  then read /home/someone/x\n- why: the switch at 10.20.30.42 is slow";
        let mut store = SqliteStore::in_memory().unwrap();
        let text = file("global", fields);
        let report = store.import(&text, None).unwrap();
        assert_eq!(report.added.len(), 1, "{report:?}");
        let record = store.get(report.added[0]).unwrap();
        assert_eq!(record.body.context, "uploading from <ip>");
        // A line that is not a field is not read, for any scope.
        assert_eq!(record.body.note, "retry the upload to <ip> once");
        assert_eq!(
            record.body.meta.why.as_deref(),
            Some("the switch at <ip> is slow")
        );
        assert!(record.body.meta.paths.is_empty());
        assert_eq!(record.body.meta.check, None);
        assert!(record.pinned);
        assert!((record.confidence.value() - 0.7).abs() < 0.001);
        // The same file again is a duplicate, as the stored text is what is compared.
        let again = store.import(&text, None).unwrap();
        assert_eq!((again.added.len(), again.duplicates), (0, 1));

        // Nothing is stored when the note is empty or only private details.
        for note in ["", "/home/someone/x 10.20.30.40"] {
            let text = file("global", &format!("- when: x\n- note: {note}"));
            let report = store.import(&text, None).unwrap();
            assert!(report.added.is_empty(), "{report:?}");
            assert_eq!(report.refused.len(), 1);
            assert!(!report.refused[0].contains("someone"));
        }
        assert_eq!(store.all(true).unwrap().len(), 1);

        for scope in [Scope::Project("p1".into()), Scope::Game("g".into())] {
            let report = store.import(&file(&scope.to_db(), fields), None).unwrap();
            assert_eq!(report.added.len(), 1, "{report:?}");
            let body = store.get(report.added[0]).unwrap().body;
            assert_eq!(body.context, "uploading  from 10.20.30.41");
            assert_eq!(body.note, "retry the upload to 10.20.30.40 once");
            assert_eq!(
                body.meta.why.as_deref(),
                Some("the switch at 10.20.30.42 is slow")
            );
            assert_eq!(body.meta.paths, ["src/secret_plan/**"]);
        }
    }
}
