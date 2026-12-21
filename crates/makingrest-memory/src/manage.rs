//! What a person can do to memory from the app or the command line: edit, pin, change
//! scope, merge, retire, restore, delete, and purge, plus the tombstones that keep a
//! deleted note from coming back. See "Settings, UI, and CLI" in docs/memory-v2.md.

use crate::ckey::canonical_key;
use crate::reflect::looks_like_directive;
use crate::sqlite::{backend, project_id_of, push_history, scope_id_of};
use crate::tidy::{ACTION_CHARS, TRIGGER_CHARS, cut_to, sanitize_for_global};
use crate::{
    ChangeKind, Confidence, MemoryError, RecordId, RecordStatus, Scope, SqliteStore, redact,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

/// The meta key prefix the sweep writes global proposals under.
const PROPOSAL_PREFIX: &str = "global_proposal:";
/// The value a proposal gets once a person applied it.
const PROPOSAL_APPLIED: &str = "applied";
/// The value a proposal gets once a person said no.
const PROPOSAL_DISMISSED: &str = "dismissed";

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
    /// global sanitizer, which removes absolute paths and project names.
    pub fn set_scope(&mut self, id: RecordId, scope: Scope) -> Result<(), MemoryError> {
        let record = self.get(id)?;
        if record.body.scope == scope {
            return Ok(());
        }
        let (trigger, action) = if scope == Scope::Global {
            let names: Vec<String> = self
                .projects()?
                .into_iter()
                .map(|p| p.name.to_lowercase())
                .collect();
            let action = sanitize_for_global(&record.body.note, &names);
            if action.is_empty() {
                return Err(MemoryError::Backend(
                    "after removing paths and project names nothing is left, so this note stays with its project".into(),
                ));
            }
            (sanitize_for_global(&record.body.context, &names), action)
        } else {
            (record.body.context.clone(), record.body.note.clone())
        };
        if trigger != record.body.context || action != record.body.note {
            self.rewrite(id, &trigger, &action, None, "sanitized to become global")?;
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
        let tombstone = self.bury(&record, "purged")?;
        let n = id.0 as i64;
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

    /// Lessons the sweep proposed for global that a person has not settled yet, with the
    /// text they would have once the project names are stripped.
    pub fn global_proposals(&self) -> Result<Vec<(RecordId, String)>, MemoryError> {
        let mut out = Vec::new();
        for (key, text) in self.meta_with_prefix(PROPOSAL_PREFIX)? {
            if text == PROPOSAL_APPLIED || text == PROPOSAL_DISMISSED {
                continue;
            }
            let Ok(id) = key.trim_start_matches(PROPOSAL_PREFIX).parse::<u64>() else {
                continue;
            };
            let Ok(record) = self.get(RecordId(id)) else {
                continue;
            };
            if matches!(record.body.scope, Scope::Project(_) | Scope::Game(_))
                && matches!(record.status, RecordStatus::Active | RecordStatus::Flagged)
            {
                out.push((RecordId(id), text));
            }
        }
        Ok(out)
    }

    /// Applies a global proposal (moves the record to global) or dismisses it. Either
    /// way the sweep does not propose it again.
    pub fn settle_proposal(&mut self, id: RecordId, accept: bool) -> Result<(), MemoryError> {
        if accept {
            self.set_scope(id, Scope::Global)?;
        }
        let value = if accept {
            PROPOSAL_APPLIED
        } else {
            PROPOSAL_DISMISSED
        };
        self.set_meta(&format!("{PROPOSAL_PREFIX}{}", id.0), value)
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
    /// the same way an edit is.
    pub fn add_note(
        &mut self,
        kind: crate::RecordKind,
        scope: Scope,
        trigger: &str,
        action: &str,
        topic: Option<crate::Topic>,
    ) -> Result<RecordId, MemoryError> {
        let action = cut_to(redact(action.trim()).as_str(), ACTION_CHARS);
        let trigger = cut_to(redact(trigger.trim()).as_str(), TRIGGER_CHARS);
        if action.is_empty() {
            return Err(MemoryError::Backend("the note text is empty".into()));
        }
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
