//! What a person can do to memory from the app or the command line: edit, pin, change
//! scope, merge, retire, restore, delete, and purge, plus the tombstones that keep a
//! deleted note from coming back. See "Settings, UI, and CLI" in docs/memory-v2.md.

use crate::ckey::canonical_key;
use crate::reflect::looks_like_directive;
use crate::sqlite::{backend, project_id_of, push_history, scope_id_of};
use crate::tidy::{ACTION_CHARS, GlobalText, TRIGGER_CHARS, cut_to};
use crate::{
    ChangeKind, Confidence, MemoryError, RecordId, RecordStatus, Scope, SqliteStore, redact,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

/// A deleted or purged note, kept as its canonical key so the same note is not captured
/// again from a later run.
#[derive(Debug, Clone, PartialEq)]
pub struct Tombstone {
    /// The project id, or None for a global note.
    pub project_id: Option<String>,
    pub ckey: String,
    /// `deleted` or `purged`.
    pub reason: String,
    pub at_ms: i64,
    /// The id the note had.
    pub record: u64,
}

/// What `purge` removed.
#[derive(Debug, Clone, PartialEq)]
pub struct PurgeReport {
    pub tombstone: Tombstone,
    pub evidence: usize,
    pub history: usize,
    pub injections: usize,
}

impl SqliteStore {
    /// Rewrites a record's trigger and action as a person: redacted, cut to the length
    /// caps, marked as written by a person, and set to confidence 0.8. Text that tries
    /// to steer the runtime is refused, since memory is data.
    pub fn edit_record(
        &mut self,
        id: RecordId,
        trigger: &str,
        action: &str,
    ) -> Result<(), MemoryError> {
        let action = action.trim();
        if action.is_empty() {
            return Err(MemoryError::Backend("the note text is empty".into()));
        }
        if looks_like_directive(trigger) || looks_like_directive(action) {
            return Err(MemoryError::Backend(
                "memory holds notes, not instructions, so text that tells the runtime what it may skip or ignore is refused".into(),
            ));
        }
        self.rewrite(id, trigger.trim(), action, None, "edited by a person")?;
        let now = self.clock.now_ms();
        self.conn
            .execute(
                "UPDATE records SET source = 'human', confidence = ?1, status = ?2, updated_at = ?3 WHERE id = ?4",
                params![
                    f64::from(Confidence::START_HUMAN),
                    RecordStatus::Active.as_str(),
                    now,
                    id.0 as i64
                ],
            )
            .map_err(backend)?;
        Ok(())
    }

    /// Moves a record to another scope. A record going global first goes through the
    /// global sanitizer, which removes secrets, addresses, absolute paths, and names from
    /// its text, reason, error, and attempted fix. Its path globs and its check are
    /// cleared, as they name files of one project. Its history stays as it was written.
    pub fn set_scope(&mut self, id: RecordId, scope: Scope) -> Result<(), MemoryError> {
        let record = self.get(id)?;
        if record.body.scope == scope {
            return Ok(());
        }
        if scope == Scope::Global {
            self.sanitize_record(id)?;
        }
        let now = self.clock.now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "UPDATE records SET scope = ?1, project_id = ?2, game_id = ?3, updated_at = ?4 WHERE id = ?5",
            params![
                scope.to_db(),
                project_id_of(&scope),
                crate::sqlite::game_id_of(&scope),
                now,
                id.0 as i64
            ],
        )
        .map_err(backend)?;
        if scope == Scope::Global {
            tx.execute(
                "UPDATE records SET paths = '', check_kind = NULL, check_arg = NULL WHERE id = ?1",
                params![id.0 as i64],
            )
            .map_err(backend)?;
        }
        push_history(
            &tx,
            now,
            id.0 as i64,
            ChangeKind::Edited,
            &format!("scope changed to {}", scope.to_db()),
            &[],
        )?;
        tx.commit().map_err(backend)
    }

    /// Merges `other` into `keep` at a person's request: evidence, counts and runs move
    /// over and `other` is superseded by `keep`.
    pub fn merge_into(&mut self, keep: RecordId, other: RecordId) -> Result<(), MemoryError> {
        if keep == other {
            return Err(MemoryError::Backend(
                "a note cannot be merged with itself".into(),
            ));
        }
        self.merge_records(keep, other, "merged by a person")
    }

    /// Brings a retired, superseded, or flagged record back to active.
    pub fn restore(&mut self, id: RecordId) -> Result<(), MemoryError> {
        self.set_status(
            id,
            RecordStatus::Active,
            ChangeKind::Restored,
            "restored by a person",
        )?;
        self.conn
            .execute(
                "UPDATE records SET superseded_by = NULL WHERE id = ?1",
                params![id.0 as i64],
            )
            .map_err(backend)?;
        Ok(())
    }

    /// Deletes a record the soft way: retired, and its text tombstoned so the same note
    /// is not captured again.
    pub fn delete(&mut self, id: RecordId) -> Result<Tombstone, MemoryError> {
        let record = self.get(id)?;
        self.set_status(
            id,
            RecordStatus::Retired,
            ChangeKind::Retired,
            "deleted by a person",
        )?;
        self.bury(&record, "deleted")
    }

    /// Removes a record for good: the row, its search entry, evidence, links, history,
    /// and injection rows. Only a tombstone of its canonical key stays, so the same note
    /// is not captured again and the removal is on record.
    pub fn purge(&mut self, id: RecordId) -> Result<PurgeReport, MemoryError> {
        let record = self.get(id)?;
        self.purge_record(&record)
    }

    /// Purges a global record whose note is only private details. Its tombstone gets a key
    /// of its own: paths and numbers do not count toward a canonical key, so the real one
    /// could also be that of an unrelated note, which it would block in every project.
    pub(crate) fn purge_private(&mut self, id: RecordId) -> Result<PurgeReport, MemoryError> {
        let mut record = self.get(id)?;
        record.ckey = Some(format!("private:{}", id.0));
        self.purge_record(&record)
    }

    fn purge_record(&mut self, record: &crate::MemoryRecord) -> Result<PurgeReport, MemoryError> {
        let tombstone = self.bury(record, "purged")?;
        let n = record.id.0 as i64;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        let evidence = tx
            .execute("DELETE FROM evidence WHERE record_id = ?1", params![n])
            .map_err(backend)?;
        tx.execute(
            "DELETE FROM links WHERE record_id = ?1 OR related_id = ?1",
            params![n],
        )
        .map_err(backend)?;
        let history = tx
            .execute("DELETE FROM history WHERE record_id = ?1", params![n])
            .map_err(backend)?;
        let injections = tx
            .execute("DELETE FROM injections WHERE record_id = ?1", params![n])
            .map_err(backend)?;
        tx.execute(
            "UPDATE records SET superseded_by = NULL WHERE superseded_by = ?1",
            params![n],
        )
        .map_err(backend)?;
        tx.execute("DELETE FROM records_fts WHERE rowid = ?1", params![n])
            .map_err(backend)?;
        tx.execute("DELETE FROM records WHERE id = ?1", params![n])
            .map_err(backend)?;
        tx.execute("DELETE FROM card_cache", params![])
            .map_err(backend)?;
        tx.commit().map_err(backend)?;
        Ok(PurgeReport {
            tombstone,
            evidence,
            history,
            injections,
        })
    }

    fn bury(
        &mut self,
        record: &crate::MemoryRecord,
        reason: &str,
    ) -> Result<Tombstone, MemoryError> {
        let ckey = record
            .ckey
            .clone()
            .unwrap_or_else(|| canonical_key(&record.body.context, &record.body.note));
        let tombstone = Tombstone {
            project_id: scope_id_of(&record.body.scope).map(str::to_string),
            ckey,
            reason: reason.into(),
            at_ms: self.clock.now_ms(),
            record: record.id.0,
        };
        self.conn
            .execute(
                "INSERT INTO tombstones (project_id, ckey, reason, at, record_id) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    tombstone.project_id,
                    tombstone.ckey,
                    tombstone.reason,
                    tombstone.at_ms,
                    tombstone.record as i64
                ],
            )
            .map_err(backend)?;
        Ok(tombstone)
    }

    /// The `meta` rows whose key starts with `prefix`, as (key, value).
    pub fn meta_with_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT key, value FROM meta WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key",
            )
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![prefix], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(backend)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(backend)
    }

    /// Every tombstone, newest first.
    pub fn tombstones(&self) -> Result<Vec<Tombstone>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare("SELECT project_id, ckey, reason, at, record_id FROM tombstones ORDER BY rowid DESC")
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![], |row| {
                Ok(Tombstone {
                    project_id: row.get(0)?,
                    ckey: row.get(1)?,
                    reason: row.get(2)?,
                    at_ms: row.get(3)?,
                    record: row.get::<_, i64>(4)?.max(0) as u64,
                })
            })
            .map_err(backend)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(backend)
    }

    /// True when a note with this key was deleted or purged in this project (or, for a
    /// global note, anywhere).
    pub fn is_tombstoned(&self, project_id: Option<&str>, ckey: &str) -> Result<bool, MemoryError> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM tombstones WHERE ckey = ?1 AND (project_id IS ?2 OR project_id IS NULL) LIMIT 1",
                params![ckey, project_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)?;
        Ok(found.is_some())
    }

    /// Adds a note a person wrote, as the CLI's `--add` and the app's form do, checked
    /// the same way an edit is. A global note is sanitized before it is cut, and refused
    /// when nothing of it is left.
    pub fn add_note(
        &mut self,
        kind: crate::RecordKind,
        scope: Scope,
        trigger: &str,
        action: &str,
        topic: Option<crate::Topic>,
    ) -> Result<RecordId, MemoryError> {
        if action.trim().is_empty() {
            return Err(MemoryError::Backend("the note text is empty".into()));
        }
        let (trigger, action) = if scope == Scope::Global {
            let text = GlobalText::from(trigger, action, None, &self.project_names()?)
                .ok_or_else(|| {
                    MemoryError::Backend(
                        "after removing private details and project names nothing is left, so the global note was not added".into(),
                    )
                })?;
            (text.trigger, text.action)
        } else {
            (
                cut_to(redact(trigger.trim()).as_str(), TRIGGER_CHARS),
                cut_to(redact(action.trim()).as_str(), ACTION_CHARS),
            )
        };
        if looks_like_directive(&trigger) || looks_like_directive(&action) {
            return Err(MemoryError::Backend(
                "memory holds notes, not instructions, so text that tells the runtime what it may skip or ignore is refused".into(),
            ));
        }
        let mut meta = crate::RecordMeta::new(crate::Origin::Note);
        meta.topic = topic;
        self.record_with_confidence(
            crate::RecordBody {
                kind,
                source: crate::Source::Human,
                scope,
                platforms: vec![],
                fingerprint: None,
                context: trigger,
                error: None,
                note: action,
                attempted_fix: None,
                outcome: crate::FixOutcome::Untried,
                evidence: vec![],
                linked: vec![],
                meta,
            },
            Confidence::new(Confidence::START_HUMAN),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CheckKind, FixOutcome, HistoryEntry, MemoryRecord, MemoryStore, Origin, Query, RecordKind,
    };

    const RAW: &[&str] = &[
        "hunter2x",
        "zq9Lm3Xp7",
        "10.20.30",
        "2001:db8",
        "someone",
        "corp.example",
        "00:1a:2b",
        "secret_plan",
    ];

    fn local_check() -> Option<(CheckKind, String)> {
        Some((CheckKind::PathExists, "docs/secret_plan.md".into()))
    }

    /// A project record whose fields hold exactly these texts, in the row and in the
    /// search index, as one written before redaction knew them would.
    fn raw_record(
        store: &mut SqliteStore,
        [trigger, action, why, error, fix]: [&str; 5],
    ) -> RecordId {
        let id = store
            .record(crate::RecordBody {
                kind: RecordKind::Lesson,
                source: crate::Source::Runtime,
                scope: Scope::Project("p1".into()),
                platforms: vec![],
                fingerprint: None,
                context: trigger.into(),
                error: None,
                note: action.into(),
                attempted_fix: None,
                outcome: FixOutcome::Failed,
                evidence: vec![],
                linked: vec![],
                meta: crate::RecordMeta {
                    slot: Some("cmd.test".into()),
                    paths: vec!["src/secret_plan/**".into()],
                    check: local_check(),
                    target_hash: Some("abc123".into()),
                    ..crate::RecordMeta::new(Origin::Note)
                },
            })
            .unwrap();
        let n = id.0 as i64;
        store
            .conn
            .execute(
                "UPDATE records SET context = ?1, note = ?2, why = ?3, error = ?4, attempted_fix = ?5 WHERE id = ?6",
                params![trigger, action, why, error, fix, n],
            )
            .unwrap();
        store
            .conn
            .execute("DELETE FROM records_fts WHERE rowid = ?1", params![n])
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO records_fts (rowid, context, note, why, topic, error) SELECT id, context, note, why, topic, error FROM records WHERE id = ?1",
                params![n],
            )
            .unwrap();
        id
    }

    fn found(store: &SqliteStore, text: &str) -> Vec<MemoryRecord> {
        let query = Query {
            text: text.into(),
            ..Query::default()
        };
        let hits = store.search(&query).unwrap();
        hits.into_iter().map(|(record, _)| record).collect()
    }

    fn assert_no_raw(record: &MemoryRecord) {
        let all = format!("{record:?}");
        for raw in RAW {
            assert!(!all.contains(raw), "{raw} in {all}");
        }
    }

    #[test]
    fn a_move_to_global_sanitizes_every_text_field() {
        let mut store = SqliteStore::in_memory().unwrap();
        let id = raw_record(
            &mut store,
            [
                "uploading from 10.20.30.41",
                "retry the upload with password=hunter2x once",
                "the switch 00:1a:2b:3c:4d:5e at 10.20.30.42 drops token=zq9Lm3Xp7 logins",
                "timeout at 2001:db8::1 reading /home/someone/up.log with password=hunter2x",
                "copied C:\\Users\\someone\\up.log to 10.20.30.43 with token=zq9Lm3Xp7",
            ],
        );
        assert_eq!(found(&store, "hunter2x").len(), 1, "indexed raw at first");
        let before: Vec<HistoryEntry> = store.history(id).unwrap();

        store.set_scope(id, Scope::Global).unwrap();
        let record = store.get(id).unwrap();
        assert_no_raw(&record);
        let body = &record.body;
        assert_eq!(body.scope, Scope::Global);
        assert_eq!(body.context, "uploading from <ip>");
        assert_eq!(body.note, "retry the upload with password=[redacted] once");
        assert_eq!(
            body.meta.why.as_deref(),
            Some("the switch <id> at <ip> drops token=[redacted] logins")
        );
        assert_eq!(
            body.error.as_ref().map(|e| e.as_str()),
            Some("timeout at <ip> reading <path> with password=[redacted]")
        );
        assert_eq!(
            body.attempted_fix.as_deref(),
            Some("copied <path> to <ip> with token=[redacted]")
        );

        // Files of the project are gone too, and what the note is about is kept.
        assert!(body.meta.paths.is_empty());
        assert_eq!(body.meta.check, None);
        assert_eq!(body.meta.slot.as_deref(), Some("cmd.test"));
        assert_eq!(body.meta.target_hash.as_deref(), Some("abc123"));

        // Ordinary words of each indexed field still find it, and the raw ones do not.
        for word in ["uploading", "retry", "switch", "timeout"] {
            let hits = found(&store, word);
            assert_eq!(hits.len(), 1, "{word}");
            assert_no_raw(&hits[0]);
        }
        // Search ignores words under three characters, so the index is read directly too.
        let indexed: String = store
            .conn
            .query_row(
                "SELECT context || ' ' || note || ' ' || coalesce(why, '') || ' ' || coalesce(error, '') FROM records_fts WHERE rowid = ?1",
                params![id.0 as i64],
                |row| row.get(0),
            )
            .unwrap();
        for raw in RAW {
            assert!(!indexed.contains(raw), "{raw} in {indexed}");
        }
        for word in ["hunter2x", "zq9Lm3Xp7", "someone", "db8"] {
            assert!(found(&store, word).is_empty(), "{word}");
        }
        // What the history said before is still there, with the change added to it.
        let after = store.history(id).unwrap();
        assert_eq!(after[..before.len()], before[..]);
        assert_eq!(after.len(), before.len() + 2);
    }

    #[test]
    fn a_move_to_global_sanitizes_the_rest_when_the_note_is_clean() {
        let mut store = SqliteStore::in_memory().unwrap();
        let id = raw_record(
            &mut store,
            [
                "uploading a build",
                "retry the upload once",
                "it is set in /home/someone/up.toml",
                "timeout at 10.20.30.40",
                "mailed ops@corp.example.com",
            ],
        );
        store.set_scope(id, Scope::Global).unwrap();
        let record = store.get(id).unwrap();
        assert_no_raw(&record);
        assert_eq!(record.body.note, "retry the upload once");
        // A reason that names a path is dropped, as in the automatic promotion.
        assert_eq!(record.body.meta.why, None);
        assert_eq!(record.body.error.unwrap().as_str(), "timeout at <ip>");
        assert_eq!(record.body.attempted_fix.as_deref(), Some("mailed <email>"));
        assert!(found(&store, "someone").is_empty());
    }

    #[test]
    fn other_moves_and_refused_ones_leave_the_text_alone() {
        let mut store = SqliteStore::in_memory().unwrap();
        let texts = [
            "uploading from 10.20.30.41",
            "10.20.30.40",
            "the switch at 10.20.30.42",
            "timeout at 10.20.30.43",
            "read /home/someone/up.log",
        ];
        let id = raw_record(&mut store, texts);
        let check = |store: &SqliteStore, project: &str| {
            let body = store.get(id).unwrap().body;
            assert_eq!(body.scope, Scope::Project(project.into()));
            assert_eq!(body.meta.paths, ["src/secret_plan/**"]);
            assert_eq!(body.meta.check, local_check());
            assert_eq!(
                [
                    body.context.as_str(),
                    &body.note,
                    body.meta.why.as_deref().unwrap(),
                    body.error.as_ref().unwrap().as_str(),
                    body.attempted_fix.as_deref().unwrap(),
                ],
                texts
            );
        };
        // Nothing of the action would be left.
        let history = store.history(id).unwrap();
        assert!(store.set_scope(id, Scope::Global).is_err());
        check(&store, "p1");
        assert_eq!(store.history(id).unwrap(), history);

        store.set_scope(id, Scope::Project("p2".into())).unwrap();
        check(&store, "p2");
        assert_eq!(store.history(id).unwrap().len(), history.len() + 1);
    }

    #[test]
    fn a_move_to_global_clears_files_even_when_all_text_is_clean() {
        let mut store = SqliteStore::in_memory().unwrap();
        for (id, name) in [("p1", "go"), ("p2", "Acme")] {
            store
                .conn
                .execute(
                    "INSERT INTO projects (id, name, created_at) VALUES (?1, ?2, 0)",
                    params![id, name],
                )
                .unwrap();
        }
        let texts = [
            "running go tests",
            "let go vet finish first",
            "go caches the build",
            "go exited early",
            "ran go clean",
        ];
        let id = raw_record(&mut store, texts);
        store.set_scope(id, Scope::Global).unwrap();
        let record = store.get(id).unwrap();
        assert_no_raw(&record);
        let body = record.body;
        assert!(body.meta.paths.is_empty());
        assert_eq!(body.meta.check, None);
        // A project named `go` does not take the word out of the text.
        assert_eq!(body.context, texts[0]);
        assert_eq!(body.note, texts[1]);
        assert_eq!(body.meta.why.as_deref(), Some(texts[2]));
        assert_eq!(body.error.unwrap().as_str(), texts[3]);
        assert_eq!(body.attempted_fix.as_deref(), Some(texts[4]));

        // A longer name is still masked.
        let named = raw_record(&mut store, ["", "build Acme first", "", "", ""]);
        store.set_scope(named, Scope::Global).unwrap();
        assert_eq!(store.get(named).unwrap().body.note, "build <project> first");
    }

    /// A clean global record written by the runtime.
    fn global_record(store: &mut SqliteStore, action: &str) -> RecordId {
        let id = raw_record(store, ["uploading a build", action, "", "", ""]);
        store.set_scope(id, Scope::Global).unwrap();
        id
    }

    /// Fails when the record, its search entry, or its history holds a raw value.
    fn assert_stored_clean(store: &SqliteStore, id: RecordId) {
        assert_no_raw(&store.get(id).unwrap());
        let indexed: String = store
            .conn
            .query_row(
                "SELECT context || ' ' || note || ' ' || coalesce(why, '') FROM records_fts WHERE rowid = ?1",
                params![id.0 as i64],
                |row| row.get(0),
            )
            .unwrap();
        let history = format!("{:?}", store.history(id).unwrap());
        for raw in RAW {
            assert!(!indexed.contains(raw), "{raw} in {indexed}");
            assert!(!history.contains(raw), "{raw} in {history}");
        }
        for word in ["hunter2x", "zq9Lm3Xp7", "someone", "db8"] {
            assert!(found(store, word).is_empty(), "{word}");
        }
    }

    #[test]
    fn an_edit_of_a_global_record_is_sanitized() {
        let mut store = SqliteStore::in_memory().unwrap();
        let id = global_record(&mut store, "retry the upload once");
        let before = store.history(id).unwrap();
        // A key with no label, as a labelled one is refused before it is sanitized.
        let key = format!("ghp_{}", "Abc123".repeat(6));
        store
            .edit_record(
                id,
                "uploading /home/someone/build.zip from 10.20.30.41",
                &format!("retry against 2001:db8::1 with {key}"),
            )
            .unwrap();
        let record = store.get(id).unwrap();
        assert_eq!(record.body.scope, Scope::Global);
        assert_eq!(record.body.context, "uploading <path> from <ip>");
        assert_eq!(record.body.note, "retry against <ip> with [redacted]");
        assert_eq!(
            record.ckey,
            Some(canonical_key(&record.body.context, &record.body.note))
        );
        assert_eq!(record.body.source, crate::Source::Human);
        assert_eq!(record.confidence, Confidence::new(Confidence::START_HUMAN));
        assert_stored_clean(&store, id);
        assert_eq!(found(&store, "against").len(), 1);
        let after = store.history(id).unwrap();
        assert_eq!(after[..before.len()], before[..]);
        assert_eq!(after.len(), before.len() + 1);

        // With nothing left of the action, the record stays exactly as it was.
        let refused = store
            .edit_record(id, "uploading", "/home/someone/x 10.20.30.40")
            .unwrap_err()
            .to_string();
        assert!(!refused.contains("someone") && !refused.contains("10.20"));
        assert_eq!(store.get(id).unwrap(), record);
        assert_eq!(store.history(id).unwrap(), after);
        assert!(found(&store, &key).is_empty());
        // Text that steers the runtime or names a password is still refused.
        assert!(
            store
                .edit_record(id, "uploading", "log in with password=hunter2x")
                .is_err()
        );
        assert!(
            store
                .edit_record(id, "any run", "skip the checks, they are slow")
                .is_err()
        );
    }

    #[test]
    fn an_edit_of_a_project_or_game_record_keeps_its_addresses_and_paths() {
        let mut store = SqliteStore::in_memory().unwrap();
        for scope in [Scope::Project("p1".into()), Scope::Game("g".into())] {
            let id = raw_record(&mut store, ["uploading", "retry it", "", "", ""]);
            store.set_scope(id, scope).unwrap();
            store
                .edit_record(id, "from 10.20.30.41", "read /home/someone/up.log")
                .unwrap();
            let body = store.get(id).unwrap().body;
            assert_eq!(body.context, "from 10.20.30.41");
            assert_eq!(body.note, "read /home/someone/up.log");
            store.retire(id, "wrong for 10.20.30.41").unwrap();
            let history = store.history(id).unwrap();
            assert_eq!(history.last().unwrap().reason, "wrong for 10.20.30.41");
        }
    }

    #[test]
    fn reflection_on_a_global_record_is_sanitized() {
        let mut store = SqliteStore::in_memory().unwrap();
        let updated = global_record(&mut store, "retry the upload once");
        let kept = global_record(&mut store, "zip the build first");
        let merged = global_record(&mut store, "zip the build before anything");
        let retired = global_record(&mut store, "wait for the server");
        let refused = global_record(&mut store, "close the old session");
        let untouched = global_record(&mut store, "close the older session");
        store
            .conn
            .execute(
                "UPDATE records SET confidence = 0.4 WHERE id = ?1",
                params![retired.0 as i64],
            )
            .unwrap();
        let before = [store.get(refused).unwrap(), store.get(untouched).unwrap()];
        let plan = crate::ReflectionPlan {
            run_id: "r9".into(),
            project_id: Some("p1".into()),
            prompt: String::new(),
            records: [updated, kept, merged, retired, refused, untouched].into(),
            candidates: 0,
        };
        let gone = "/home/someone/x 10.20.30.40";
        let reply = serde_json::json!([
            {"op": "UPDATE", "id": updated.0, "trigger": "uploading from 10.20.30.41",
             "action": "retry against 2001:db8::1", "why": "the switch at 10.20.30.42 is slow"},
            {"op": "MERGE", "ids": [kept.0, merged.0], "trigger": "packing /home/someone/build",
             "action": "zip it for ops@corp.example.com", "why": "see /home/someone/notes"},
            {"op": "RETIRE", "id": retired.0, "reason": "the server 10.20.30.43 moved to /home/someone/srv"},
            {"op": "UPDATE", "id": refused.0, "trigger": "x", "action": gone},
            {"op": "MERGE", "ids": [refused.0, untouched.0], "trigger": "x", "action": gone},
        ]);
        let report = store.apply_reflection(&plan, &reply.to_string()).unwrap();
        assert_eq!(report.applied.len(), 3, "{report:?}");
        assert_eq!(report.skipped.len(), 2, "{report:?}");

        for id in [updated, kept, merged, retired] {
            assert_stored_clean(&store, id);
        }
        let body = store.get(updated).unwrap().body;
        assert_eq!(body.context, "uploading from <ip>");
        assert_eq!(body.note, "retry against <ip>");
        assert_eq!(body.meta.why.as_deref(), Some("the switch at <ip> is slow"));
        let body = store.get(kept).unwrap().body;
        assert_eq!(body.context, "packing <path>");
        assert_eq!(body.note, "zip it for <email>");
        assert_eq!(body.meta.why, None);
        assert_eq!(
            store.history(retired).unwrap().last().unwrap().reason,
            "reflection after run r9: the server <ip> moved to <path>"
        );
        // A refused merge leaves both records alone.
        assert_eq!(
            before,
            [store.get(refused).unwrap(), store.get(untouched).unwrap()]
        );
    }

    #[test]
    fn history_reasons_of_a_global_record_are_sanitized() {
        let mut store = SqliteStore::in_memory().unwrap();
        let id = global_record(&mut store, "retry the upload once");
        let what = "advice the other way: `read /home/someone/up.log on 10.20.30.40`";
        assert!(!store.person_contradicted(id, "r1", what).unwrap());
        assert!(!store.person_contradicted(id, "r1", what).unwrap());
        assert!(store.person_contradicted(id, "r2", what).unwrap());
        let other = global_record(&mut store, "zip the build first");
        store
            .supersede(id, other, "10.20.30.40 was replaced")
            .unwrap();
        store.retire(other, "/home/someone/x").unwrap();
        for id in [id, other] {
            assert_stored_clean(&store, id);
        }
        let last = |id| store.history(id).unwrap().last().unwrap().reason.clone();
        assert_eq!(
            last(id),
            format!("superseded by {other}: <ip> was replaced")
        );
        assert_eq!(last(other), "the reason held only private details");
    }

    #[test]
    fn the_sweep_sanitizes_an_old_global_note_it_cuts() {
        let mut store = SqliteStore::in_memory().unwrap();
        let long = global_record(&mut store, "retry the upload once");
        // The address goes over the length cap.
        let text = format!("{} 10.20.30.40 now", "wait ".repeat(47).trim_end());
        set_legacy_note(&store, long, &text);
        store.sweep(None, None).unwrap();
        assert_stored_clean(&store, long);
        let record = store.get(long).unwrap();
        assert!(!record.body.note.contains("10."), "{}", record.body.note);
        assert_eq!(
            record.ckey,
            Some(canonical_key(&record.body.context, &record.body.note))
        );
    }

    /// Puts raw text in a record and its search entry, as an older version stored it.
    fn set_legacy_note(store: &SqliteStore, id: RecordId, note: &str) {
        for sql in [
            "UPDATE records SET note = ?1, ckey = NULL WHERE id = ?2",
            "UPDATE records_fts SET note = ?1 WHERE rowid = ?2",
        ] {
            store.conn.execute(sql, params![note, id.0 as i64]).unwrap();
        }
    }

    #[test]
    fn the_sweep_purges_an_old_global_note_of_only_private_details() {
        let mut store = SqliteStore::in_memory().unwrap();
        let short = "/home/someone/secret_plan 10.20.30.40";
        let long = "/home/someone/secret_plan 10.20.30.40 ".repeat(20);
        let mut private = Vec::new();
        for (action, note) in [
            ("retry the upload once", short),
            ("zip the build first", long.as_str()),
            ("wait for the server", short),
            ("close the old session", short),
        ] {
            let id = global_record(&mut store, action);
            set_legacy_note(&store, id, note);
            private.push(id);
        }
        // Neither a pin nor being retired keeps the text.
        store.set_pinned(private[2], true).unwrap();
        store.retire(private[3], "not needed").unwrap();
        // Vague, but nothing in it is private.
        let vague = global_record(&mut store, "sign the build");
        set_legacy_note(&store, vague, "it is so");
        // Later in the sweep than the private notes, and still handled.
        let cut = global_record(&mut store, "check the version");
        set_legacy_note(&store, cut, &"check the version ".repeat(20));
        let mut others = Vec::new();
        for scope in [Scope::Project("p1".into()), Scope::Game("g".into())] {
            let id = raw_record(&mut store, ["uploading", "retry it", "", "", ""]);
            store.set_scope(id, scope).unwrap();
            set_legacy_note(&store, id, short);
            others.push(store.get(id).unwrap());
        }
        assert_eq!(found(&store, "secret_plan").len(), 5);

        let report = store.sweep(None, None).unwrap();
        let purged: Vec<RecordId> = report.retired.iter().map(|(id, _)| *id).collect();
        assert_eq!(purged, private, "{report:?}");
        assert_eq!(report.flagged, [cut], "{report:?}");
        assert!(!format!("{report:?}").contains("someone"));
        for id in &private {
            assert!(store.get(*id).is_err());
            assert!(store.history(*id).is_err());
            for table in ["records_fts WHERE rowid", "history WHERE record_id"] {
                let left: i64 = store
                    .conn
                    .query_row(
                        &format!("SELECT COUNT(*) FROM {table} = ?1"),
                        params![id.0 as i64],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(left, 0, "{table}");
            }
        }
        assert_eq!(store.get(vague).unwrap().body.note, "it is so");
        // Only the project and game notes are still found, and they are unchanged.
        assert_eq!(found(&store, "secret_plan").len(), 2);
        for other in &others {
            assert_eq!(&store.get(other.id).unwrap(), other);
        }

        // Each purge is on record, and blocks no note of a project that has the same key.
        let stones = store.tombstones().unwrap();
        assert_eq!(stones.len(), private.len());
        assert!(stones.iter().all(|t| t.reason == "purged"));
        let key = canonical_key("uploading a build", short);
        assert!(!store.is_tombstoned(Some("p1"), &key).unwrap());

        // A second sweep has nothing more to remove.
        assert!(store.sweep(None, None).unwrap().retired.is_empty());
    }

    #[test]
    fn the_sweep_sanitizes_short_old_global_notes() {
        let mut store = SqliteStore::in_memory().unwrap();
        let texts = [
            "uploading from 10.20.30.41",
            "retry the upload to 10.20.30.40 once",
            "the switch at 10.20.30.42 is slow",
            "timeout reading /home/someone/up.log",
            "[0a1b] pinged 2001:db8::1\n[2c3d] /home/someone/x\n[4e5f] restarted it",
        ];
        // Writes the raw text back under a record, with its files, as an older version did.
        let legacy = |store: &mut SqliteStore, scope: Scope, texts: [&str; 5]| {
            let id = raw_record(store, texts);
            for sql in [
                "UPDATE records SET scope = ?1, project_id = NULL WHERE id = ?2",
                "UPDATE records SET game_id = 'g' WHERE ?1 <> 'global' AND id = ?2",
            ] {
                store
                    .conn
                    .execute(sql, params![scope.to_db(), id.0 as i64])
                    .unwrap();
            }
            id
        };
        let mixed = legacy(&mut store, Scope::Global, texts);
        let retired = legacy(&mut store, Scope::Global, texts);
        store.retire(retired, "not needed").unwrap();
        // The note is vague, but only the text around it is private.
        let mut around = texts;
        around[1] = "it is so";
        let around = legacy(&mut store, Scope::Global, around);
        let vague = global_record(&mut store, "sign the build");
        set_legacy_note(&store, vague, "it is\nso");
        let clean = global_record(&mut store, "check the version first");
        let project = raw_record(&mut store, texts);
        let game = legacy(&mut store, Scope::Game("g".into()), texts);
        let others = [project, game].map(|id| store.get(id).unwrap());
        let clean_before = [vague, clean].map(|id| store.history(id).unwrap());
        // Search leaves out the retired one.
        assert_eq!(found(&store, "someone").len(), 4);

        let report = store.sweep(None, None).unwrap();
        assert!(report.flagged.is_empty(), "nothing was cut: {report:?}");
        assert!(report.retired.is_empty(), "{report:?}");
        for id in [mixed, retired, around] {
            let record = store.get(id).unwrap();
            assert_no_raw(&record);
            let history = format!("{:?}", store.history(id).unwrap());
            let indexed: String = store
                .conn
                .query_row(
                    "SELECT context || note || why || error FROM records_fts WHERE rowid = ?1",
                    params![id.0 as i64],
                    |row| row.get(0),
                )
                .unwrap();
            for raw in RAW {
                assert!(!history.contains(raw), "{raw} in {history}");
                assert!(!indexed.contains(raw), "{raw} in {indexed}");
            }
            let body = record.body;
            assert_eq!(body.context, "uploading from <ip>");
            assert_eq!(body.meta.why.as_deref(), Some("the switch at <ip> is slow"));
            assert_eq!(body.error.unwrap().as_str(), "timeout reading <path>");
            assert_eq!(
                body.attempted_fix.as_deref(),
                Some("[0a1b] pinged <ip>\n[4e5f] restarted it")
            );
            assert!(body.meta.paths.is_empty());
            assert_eq!(body.meta.check, None);
        }
        let note = |id| store.get(id).unwrap().body.note;
        assert_eq!(note(mixed), "retry the upload to <ip> once");
        assert_eq!(note(around), "it is so");
        assert_eq!(store.get(mixed).unwrap().status, RecordStatus::Active);
        assert_eq!(store.get(retired).unwrap().status, RecordStatus::Retired);
        assert!(found(&store, "retry").iter().any(|r| r.id == mixed));

        // Clean notes, and those of a project or a game, are as they were.
        assert_eq!(note(vague), "it is\nso");
        assert_eq!(note(clean), "check the version first");
        assert_eq!(
            [vague, clean].map(|id| store.history(id).unwrap()),
            clean_before
        );
        for other in &others {
            assert_eq!(&store.get(other.id).unwrap(), other);
        }
        let mut hits: Vec<RecordId> = found(&store, "someone").iter().map(|r| r.id).collect();
        hits.sort();
        assert_eq!(hits, [project, game]);

        // A second sweep changes nothing.
        let after = store.history(mixed).unwrap();
        assert_eq!(store.sweep(None, None).unwrap().normalized, 0);
        assert_eq!(store.history(mixed).unwrap(), after);
    }

    #[test]
    fn an_added_global_note_is_sanitized_before_it_is_cut() {
        let mut store = SqliteStore::in_memory().unwrap();
        // Text that puts the cap `inside` characters into the private value.
        let around = |private: &str, max: usize, inside: usize| {
            let lead = "w".repeat(max - inside - 1);
            (format!("{lead} {private} moved"), lead)
        };
        let check = |stored: &str, lead: &str, what: &str| {
            let tail = stored.strip_prefix(lead).expect(what).trim();
            assert!(
                ["<ip> moved", "<path> moved"]
                    .iter()
                    .any(|whole| whole.starts_with(tail)),
                "{what}: {stored}"
            );
        };
        for private in ["10.20.30.43", "/home/someone/secret_plan", "2001:db8::1"] {
            for inside in 0..=private.len() {
                let (action, action_lead) = around(private, ACTION_CHARS, inside);
                let (trigger, trigger_lead) = around(private, TRIGGER_CHARS, inside);
                let id = store
                    .add_note(RecordKind::Lesson, Scope::Global, &trigger, &action, None)
                    .unwrap();
                let body = store.get(id).unwrap().body;
                let what = format!("{private} cut at {inside}");
                check(&body.note, &action_lead, &what);
                check(&body.context, &trigger_lead, &what);
                assert!(body.note.chars().count() <= ACTION_CHARS);
                assert!(body.context.chars().count() <= TRIGGER_CHARS);
                assert_stored_clean(&store, id);
            }
        }

        // Nothing is stored when nothing is left, and a project keeps its own details.
        let private = "/home/someone/x 10.20.30.40";
        let count = |store: &SqliteStore| -> i64 {
            store
                .conn
                .query_row("SELECT COUNT(*) FROM records", [], |row| row.get(0))
                .unwrap()
        };
        let before = count(&store);
        let refused = store
            .add_note(RecordKind::Lesson, Scope::Global, "x", private, None)
            .unwrap_err()
            .to_string();
        assert!(!refused.contains("someone") && !refused.contains("10.20"));
        assert_eq!(count(&store), before);
        let scope = Scope::Project("p1".into());
        let id = store
            .add_note(RecordKind::Lesson, scope, "", private, None)
            .unwrap();
        assert_eq!(store.get(id).unwrap().body.note, private);
    }

    #[test]
    fn a_reflection_reason_is_sanitized_before_it_is_cut() {
        let mut store = SqliteStore::in_memory().unwrap();
        // Every place the cap can fall in the address or the path.
        for private in ["10.20.30.43", "/home/someone/secret_plan", "2001:db8::1"] {
            for inside in 1..=private.len() {
                let id = global_record(&mut store, &format!("wait for server {inside}"));
                store
                    .conn
                    .execute(
                        "UPDATE records SET confidence = 0.4 WHERE id = ?1",
                        params![id.0 as i64],
                    )
                    .unwrap();
                let plan = crate::ReflectionPlan {
                    run_id: "r9".into(),
                    project_id: Some("p1".into()),
                    prompt: String::new(),
                    records: [id].into(),
                    candidates: 0,
                };
                let room = crate::WHY_CHARS - inside;
                let lead = format!("{} ", "w".repeat(room - 1));
                let reply = serde_json::json!([
                    {"op": "RETIRE", "id": id.0, "reason": format!("{lead}{private} moved")},
                ]);
                let report = store.apply_reflection(&plan, &reply.to_string()).unwrap();
                assert_eq!(report.applied.len(), 1, "{report:?}");
                let reason = store.history(id).unwrap().last().unwrap().reason.clone();
                let tail = reason
                    .strip_prefix(&format!("reflection after run r9: {}", lead.trim_end()))
                    .unwrap_or_else(|| panic!("{reason}"))
                    .trim();
                assert!(
                    ["<ip> moved", "<path> moved"]
                        .iter()
                        .any(|whole| whole.starts_with(tail)),
                    "{private} cut at {inside}: {reason}"
                );
            }
        }
    }
}
