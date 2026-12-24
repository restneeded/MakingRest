//! The tier 1 sweep and the store operations curation shares, from docs/memory-v2.md
//! (curation loop, tier 1, and migration item 4).
//!
//! The sweep runs over one project's records, or over the global records: it normalizes
//! legacy text, merges exact duplicates, re checks facts that carry a check, retires
//! records that stopped earning their place, holds the store under its caps, counts core
//! records, and makes a lesson global once enough projects hold it. Nothing it finds waits
//! for a person. It never deletes: retiring and superseding keep history.

use crate::sqlite::{backend, half_life_days, insert_evidence, push_history, recency_factor};
use crate::{
    CORE_RUNS, ChangeKind, CheckKind, Confidence, Evidence, Feedback, MemoryError, MemoryStore,
    RecordId, RecordStatus, Scope, SqliteStore, canonical_key, ckey_tokens, redact,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::path::Path;

/// Runs whose memory injections are kept for the stats; older ones are dropped.
pub const INJECTION_RUNS_KEPT: usize = 100;

/// Longest trigger, action, and reason, in characters (docs/memory-v2.md, data model).
pub const TRIGGER_CHARS: usize = 140;
pub const ACTION_CHARS: usize = 240;
pub const WHY_CHARS: usize = 160;
/// The sweep runs at run start when the last tidy is older than this many days.
pub const TIDY_EVERY_DAYS: i64 = 7;
/// Retire a record shown at least this often that never helped...
pub const RETIRE_SHOWN: u32 = 10;
/// ...and misled at least this often.
pub const RETIRE_MISLED: u32 = 2;
/// Retire a record with no use or confirmation for this many half lives...
pub const STALE_HALF_LIVES: f64 = 2.0;
/// ...while its confidence is under this.
pub const STALE_BELOW: f32 = 0.5;
/// Most active records per project and globally. Pinned records count against the cap
/// but are never retired by it.
pub const PROJECT_CAP: usize = 300;
pub const GLOBAL_CAP: usize = 100;
/// A project lesson whose canonical key is live in this many projects becomes global.
pub const GLOBAL_PROJECTS: i64 = 3;
/// A lesson only becomes global once it held in this many distinct runs, so one run's
/// guess is not given to every project.
pub const GLOBAL_AFTER_RUNS: u32 = 2;
/// How long a dropped candidate's key is remembered, so it can count as recurring.
pub const RECURRENCE_DAYS: i64 = 30;

const DAY_MS: i64 = 86_400_000;
const LAST_TIDY: &str = "last_tidy";
const CHECK_FAILED: &str = "check failed";
/// The `meta` key, with the record's id, that says whether a lesson was made global.
/// Older versions kept lessons here that waited for a person, with the proposed text as
/// the value, and `dismissed` for those the person turned down.
const GLOBAL_PREFIX: &str = "global_proposal:";
const MADE_GLOBAL: &str = "applied";
/// The start of the history reason written when a person's record wins a contradiction.
pub(crate) const PERSON_KEPT: &str = "kept over runtime evidence because a person set it";
const KEEPS_BEING_CONTRADICTED: &str = "this keeps being contradicted";

/// What one sweep did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Records given a canonical key or cut to the length caps.
    pub normalized: u32,
    /// Exact duplicates folded into another record.
    pub merged: u32,
    pub flagged: Vec<RecordId>,
    /// Retired records with the reason.
    pub retired: Vec<(RecordId, String)>,
    /// Records retired to hold the cap, also listed in `retired`.
    pub capped: u32,
    /// Live records confirmed in `CORE_RUNS` or more runs.
    pub core: u32,
    /// Lessons made global.
    pub promoted: Vec<RecordId>,
    /// A fact's check failed twice, so the project should be scanned again.
    pub rescan: bool,
}

impl SweepReport {
    pub fn is_empty(&self) -> bool {
        self.normalized == 0
            && self.merged == 0
            && self.flagged.is_empty()
            && self.retired.is_empty()
            && self.promoted.is_empty()
            && !self.rescan
    }
}

/// The columns the sweep needs, read in one query so a sweep over thousands of records
/// stays fast.
struct Row {
    id: i64,
    kind: crate::RecordKind,
    source: String,
    context: String,
    note: String,
    fingerprint: bool,
    confidence: f32,
    status: String,
    pinned: bool,
    ckey: Option<String>,
    distinct_runs: u32,
    recency_at: i64,
    last_used_at: Option<i64>,
    feedback: Feedback,
    check: Option<(CheckKind, String)>,
    evidence: i64,
}

/// Cuts `text` to `max` characters, at the last sentence end if there is one in the
/// second half, else at the last space.
pub(crate) fn cut_to(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    let half = head.len() / 2;
    if let Some(at) = head.rfind(['.', '!', '?'])
        && at >= half
    {
        return head[..=at].to_string();
    }
    match head.rfind(' ') {
        Some(at) if at >= half => head[..at].trim_end().to_string(),
        _ => head,
    }
}

impl SqliteStore {
    pub(crate) fn set_meta(&mut self, key: &str, value: &str) -> Result<(), MemoryError> {
        self.conn
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(backend)?;
        Ok(())
    }

    /// Notes that a run ended verified, so the slot values it found count as proven.
    pub fn mark_run_verified(&mut self, run_id: &str) -> Result<(), MemoryError> {
        self.set_meta(&format!("verified_run:{run_id}"), "1")
    }

    /// True when the record was written or confirmed in a run that ended verified.
    pub fn record_verified(&self, id: RecordId) -> Result<bool, MemoryError> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM evidence e JOIN meta m ON m.key = 'verified_run:' || e.value WHERE e.record_id = ?1 AND e.kind = 'run' LIMIT 1",
                params![id.0 as i64],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)?;
        Ok(found.is_some())
    }

    fn dropped_key(project_id: Option<&str>, ckey: &str) -> String {
        format!("dropped:{}:{ckey}", project_id.unwrap_or("global"))
    }

    /// Remembers a dropped candidate's key, so the same signal in a later run counts as
    /// recurring.
    pub(crate) fn remember_dropped(
        &mut self,
        project_id: Option<&str>,
        ckey: &str,
    ) -> Result<(), MemoryError> {
        let now = self.clock.now_ms().to_string();
        self.set_meta(&Self::dropped_key(project_id, ckey), &now)
    }

    /// True when a candidate with this key was dropped in the last `RECURRENCE_DAYS`.
    pub(crate) fn recurred(
        &self,
        project_id: Option<&str>,
        ckey: &str,
    ) -> Result<bool, MemoryError> {
        let at = self
            .meta(&Self::dropped_key(project_id, ckey))?
            .and_then(|v| v.parse::<i64>().ok());
        Ok(at.is_some_and(|at| self.clock.now_ms() - at <= RECURRENCE_DAYS * DAY_MS))
    }

    pub(crate) fn forget_dropped(
        &mut self,
        project_id: Option<&str>,
        ckey: &str,
    ) -> Result<(), MemoryError> {
        self.conn
            .execute(
                "DELETE FROM meta WHERE key = ?1",
                params![Self::dropped_key(project_id, ckey)],
            )
            .map_err(backend)?;
        Ok(())
    }

    /// Links two records both ways, once.
    pub fn add_link(&mut self, a: RecordId, b: RecordId) -> Result<(), MemoryError> {
        for (from, to) in [(a, b), (b, a)] {
            let exists: Option<i64> = self
                .conn
                .query_row(
                    "SELECT 1 FROM links WHERE record_id = ?1 AND related_id = ?2",
                    params![from.0 as i64, to.0 as i64],
                    |row| row.get(0),
                )
                .optional()
                .map_err(backend)?;
            if exists.is_none() {
                self.conn
                    .execute(
                        "INSERT INTO links (record_id, related_id) VALUES (?1, ?2)",
                        params![from.0 as i64, to.0 as i64],
                    )
                    .map_err(backend)?;
            }
        }
        Ok(())
    }

    /// Pins or unpins a record. A pinned record is never retired by a cap, never merged
    /// away, and never changed by reflection.
    pub fn set_pinned(&mut self, id: RecordId, pinned: bool) -> Result<(), MemoryError> {
        self.get(id)?;
        let now = self.clock.now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "UPDATE records SET pinned = ?1, updated_at = ?2 WHERE id = ?3",
            params![i64::from(pinned), now, id.0 as i64],
        )
        .map_err(backend)?;
        let reason = if pinned { "pinned" } else { "unpinned" };
        push_history(&tx, now, id.0 as i64, ChangeKind::Pinned, reason, &[])?;
        tx.commit().map_err(backend)
    }

    /// Refreshes the time a record was last used, which resets its decay clock.
    pub fn touch(&mut self, id: RecordId) -> Result<(), MemoryError> {
        self.conn
            .execute(
                "UPDATE records SET last_used_at = ?1 WHERE id = ?2",
                params![self.clock.now_ms(), id.0 as i64],
            )
            .map_err(backend)?;
        Ok(())
    }

    /// Rewrites a record's trigger, action, and reason, redacted and cut to the length
    /// caps, with a new canonical key and search entry. Confidence and history stay.
    pub(crate) fn rewrite(
        &mut self,
        id: RecordId,
        trigger: &str,
        action: &str,
        why: Option<&str>,
        reason: &str,
    ) -> Result<(), MemoryError> {
        self.get(id)?;
        let trigger = cut_to(redact(trigger).as_str(), TRIGGER_CHARS);
        let action = cut_to(redact(action).as_str(), ACTION_CHARS);
        let why = why.map(|w| cut_to(redact(w).as_str(), WHY_CHARS));
        let ckey = canonical_key(&trigger, &action);
        let now = self.clock.now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "UPDATE records SET context = ?1, note = ?2, why = ?3, ckey = ?4, tokens = 0, updated_at = ?5 WHERE id = ?6",
            params![trigger, action, why, ckey, now, id.0 as i64],
        )
        .map_err(backend)?;
        tx.execute(
            "DELETE FROM records_fts WHERE rowid = ?1",
            params![id.0 as i64],
        )
        .map_err(backend)?;
        tx.execute(
            "INSERT INTO records_fts (rowid, context, note, why, topic, error) SELECT id, context, note, why, topic, error FROM records WHERE id = ?1",
            params![id.0 as i64],
        )
        .map_err(backend)?;
        push_history(&tx, now, id.0 as i64, ChangeKind::Edited, reason, &[])?;
        tx.commit().map_err(backend)
    }

    /// Folds `other` into `keep`: evidence, counts, runs, and feedback move over, and
    /// `other` is superseded by `keep` with its history kept.
    pub(crate) fn merge_records(
        &mut self,
        keep: RecordId,
        other: RecordId,
        reason: &str,
    ) -> Result<(), MemoryError> {
        let gone = self.get(other)?;
        self.get(keep)?;
        let now = self.clock.now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        let evidence: Vec<Evidence> = gone.body.evidence.clone();
        insert_evidence(&tx, keep.0 as i64, &evidence)?;
        tx.execute(
            "UPDATE records SET confirmations = confirmations + ?1, contradictions = contradictions + ?2, shown = shown + ?3, helped = helped + ?4, misled = misled + ?5, distinct_runs = MAX(distinct_runs, ?6), updated_at = ?7 WHERE id = ?8",
            params![
                i64::from(gone.confirmations),
                i64::from(gone.contradictions),
                i64::from(gone.feedback.shown),
                i64::from(gone.feedback.helped),
                i64::from(gone.feedback.misled),
                i64::from(gone.distinct_runs),
                now,
                keep.0 as i64
            ],
        )
        .map_err(backend)?;
        push_history(
            &tx,
            now,
            keep.0 as i64,
            ChangeKind::Merged,
            &format!("merged {other}: {reason}"),
            &[],
        )?;
        tx.commit().map_err(backend)?;
        self.supersede(other, keep, reason)
    }

    /// A person's record met runtime evidence against it. The first time, the person
    /// wins and the record is left as it is. A second time from another run flags it, so
    /// runs see it as doubtful. Returns true when it was flagged.
    pub(crate) fn person_contradicted(
        &mut self,
        id: RecordId,
        run_id: &str,
        what: &str,
    ) -> Result<bool, MemoryError> {
        let earlier: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT reason FROM history WHERE record_id = ?1 AND change = 'contradicted' AND reason LIKE ?2",
                )
                .map_err(backend)?;
            let rows = stmt
                .query_map(params![id.0 as i64, format!("{PERSON_KEPT}%")], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(backend)?;
            rows.collect::<Result<_, _>>().map_err(backend)?
        };
        let marker = format!("(run {run_id})");
        if earlier.iter().any(|r| r.contains(&marker)) {
            return Ok(false);
        }
        let now = self.clock.now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "UPDATE records SET contradictions = contradictions + 1, updated_at = ?1 WHERE id = ?2",
            params![now, id.0 as i64],
        )
        .map_err(backend)?;
        push_history(
            &tx,
            now,
            id.0 as i64,
            ChangeKind::Contradicted,
            &format!("{PERSON_KEPT} {marker}: {what}"),
            &[Evidence::Run(run_id.to_string())],
        )?;
        tx.commit().map_err(backend)?;
        if earlier.is_empty() {
            return Ok(false);
        }
        self.set_status(
            id,
            RecordStatus::Flagged,
            ChangeKind::Flagged,
            KEEPS_BEING_CONTRADICTED,
        )?;
        Ok(true)
    }

    /// The last time the tidy ran, in store milliseconds.
    pub fn last_tidy(&self) -> Result<Option<i64>, MemoryError> {
        Ok(self.meta(LAST_TIDY)?.and_then(|v| v.parse().ok()))
    }

    /// True when the sweep has not run in `TIDY_EVERY_DAYS`.
    pub fn sweep_due(&self) -> Result<bool, MemoryError> {
        Ok(match self.last_tidy()? {
            Some(at) => self.clock.now_ms() - at > TIDY_EVERY_DAYS * DAY_MS,
            None => true,
        })
    }

    fn sweep_rows(&self, project_id: Option<&str>) -> Result<Vec<Row>, MemoryError> {
        let filter = if project_id.is_some() {
            "r.project_id = ?1"
        } else {
            "r.scope = 'global' AND ?1 IS NULL"
        };
        let sql = format!(
            "SELECT r.id, r.kind, r.source, r.context, r.note, r.fingerprint IS NOT NULL, r.confidence, r.confirmations, r.status, r.pinned, r.ckey, r.distinct_runs, r.recency_at, r.last_used_at, r.shown, r.helped, r.misled, r.check_kind, r.check_arg, (SELECT COUNT(*) FROM evidence e WHERE e.record_id = r.id) FROM records r WHERE r.status IN ('active', 'flagged') AND {filter} ORDER BY r.id"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(backend)?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                let kind: String = row.get(1)?;
                let check_kind: Option<String> = row.get(17)?;
                let check_arg: Option<String> = row.get(18)?;
                Ok((
                    kind,
                    check_kind,
                    check_arg,
                    Row {
                        id: row.get(0)?,
                        kind: crate::RecordKind::Fact,
                        source: row.get(2)?,
                        context: row.get(3)?,
                        note: row.get(4)?,
                        fingerprint: row.get(5)?,
                        confidence: row.get::<_, f64>(6)? as f32,
                        status: row.get(8)?,
                        pinned: row.get::<_, i64>(9)? != 0,
                        ckey: row.get(10)?,
                        distinct_runs: row.get::<_, i64>(11)?.max(0) as u32,
                        recency_at: row.get(12)?,
                        last_used_at: row.get(13)?,
                        feedback: Feedback {
                            shown: row.get::<_, i64>(14)?.max(0) as u32,
                            helped: row.get::<_, i64>(15)?.max(0) as u32,
                            misled: row.get::<_, i64>(16)?.max(0) as u32,
                        },
                        check: None,
                        evidence: row.get(19)?,
                    },
                ))
            })
            .map_err(backend)?;
        let mut out = Vec::new();
        for row in rows {
            let (kind, check_kind, check_arg, mut r) = row.map_err(backend)?;
            let Some(kind) = crate::RecordKind::parse(&kind) else {
                continue;
            };
            r.kind = kind;
            r.check = match (check_kind.as_deref().and_then(CheckKind::parse), check_arg) {
                (Some(kind), Some(arg)) => Some((kind, arg)),
                _ => None,
            };
            out.push(r);
        }
        Ok(out)
    }

    /// Runs the sweep when it is due, over the project's records and the global ones.
    pub fn sweep_if_due(
        &mut self,
        project_id: Option<&str>,
        root: Option<&Path>,
    ) -> Result<Option<SweepReport>, MemoryError> {
        if !self.sweep_due()? {
            return Ok(None);
        }
        let mut report = match project_id {
            Some(id) => self.sweep(Some(id), root)?,
            None => SweepReport::default(),
        };
        let global = self.sweep(None, None)?;
        report.normalized += global.normalized;
        report.merged += global.merged;
        report.flagged.extend(global.flagged);
        report.retired.extend(global.retired);
        report.capped += global.capped;
        report.core += global.core;
        self.compact_storage()?;
        Ok(Some(report))
    }

    /// Keeps the database file small. The `injections` table gains a row every time a
    /// record is shown, and only recent runs are ever read back, so rows of runs before
    /// the newest `INJECTION_RUNS_KEPT` are dropped. When most of the file is free pages
    /// after that, it is rewritten.
    pub fn compact_storage(&mut self) -> Result<(), MemoryError> {
        self.conn
            .execute(
                "DELETE FROM injections WHERE run_id NOT IN (
                    SELECT run_id FROM injections GROUP BY run_id
                    ORDER BY MAX(rowid) DESC LIMIT ?1)",
                params![INJECTION_RUNS_KEPT as i64],
            )
            .map_err(backend)?;
        let pages: i64 = self
            .conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .map_err(backend)?;
        let free: i64 = self
            .conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .map_err(backend)?;
        if pages > 256 && free * 4 > pages {
            self.conn.execute_batch("VACUUM").map_err(backend)?;
        }
        Ok(())
    }

    /// The tier 1 sweep over one project's records (`Some`) or the global records
    /// (`None`). `root` is the project folder, used to re check facts; without it the
    /// checks are skipped.
    pub fn sweep(
        &mut self,
        project_id: Option<&str>,
        root: Option<&Path>,
    ) -> Result<SweepReport, MemoryError> {
        let mut report = SweepReport::default();
        let now = self.clock.now_ms();
        let mut rows = self.sweep_rows(project_id)?;

        // Normalize: every record gets a canonical key, and legacy text over the caps
        // is cut at a sentence end and flagged, since a part of it is gone. A later
        // confirmation makes it active again.
        for row in &mut rows {
            let long = row.context.chars().count() > TRIGGER_CHARS
                || row.note.chars().count() > ACTION_CHARS;
            if long && !row.fingerprint {
                let trigger = cut_to(&row.context, TRIGGER_CHARS);
                let action = cut_to(&row.note, ACTION_CHARS);
                self.rewrite(
                    RecordId(row.id as u64),
                    &trigger,
                    &action,
                    None,
                    "cut to the length caps",
                )?;
                if row.status == "active" {
                    self.set_status(
                        RecordId(row.id as u64),
                        RecordStatus::Flagged,
                        ChangeKind::Flagged,
                        "the text was cut to fit",
                    )?;
                    row.status = "flagged".into();
                    report.flagged.push(RecordId(row.id as u64));
                }
                row.context = trigger;
                row.note = action;
                row.ckey = Some(canonical_key(&row.context, &row.note));
                report.normalized += 1;
            } else if row.ckey.is_none() {
                let ckey = canonical_key(&row.context, &row.note);
                self.conn
                    .execute(
                        "UPDATE records SET ckey = ?1 WHERE id = ?2",
                        params![ckey, row.id],
                    )
                    .map_err(backend)?;
                row.ckey = Some(ckey);
                report.normalized += 1;
            }
        }

        // Exact duplicates merge into the pinned one, else the most confident. Records
        // with a fingerprint are left to the v1 consolidation, which keys on it.
        let mut by_key: std::collections::BTreeMap<String, Vec<usize>> = Default::default();
        for (i, row) in rows.iter().enumerate() {
            if !row.fingerprint
                && let Some(ckey) = &row.ckey
            {
                by_key.entry(ckey.clone()).or_default().push(i);
            }
        }
        let mut gone = std::collections::HashSet::new();
        for group in by_key.values().filter(|g| g.len() > 1) {
            let mut group = group.clone();
            group.sort_by(|a, b| {
                let (a, b) = (&rows[*a], &rows[*b]);
                b.pinned
                    .cmp(&a.pinned)
                    .then(b.confidence.total_cmp(&a.confidence))
                    .then(a.id.cmp(&b.id))
            });
            let keep = RecordId(rows[group[0]].id as u64);
            for &i in &group[1..] {
                if rows[i].pinned {
                    continue;
                }
                self.merge_records(keep, RecordId(rows[i].id as u64), "an exact duplicate")?;
                gone.insert(rows[i].id);
                report.merged += 1;
            }
        }
        rows.retain(|r| !gone.contains(&r.id));

        // Re check facts that carry a check. A first failure flags, a second retires and
        // asks for a rescan.
        if let Some(root) = root {
            for row in &mut rows {
                let Some((kind, arg)) = &row.check else {
                    continue;
                };
                if check_holds(root, *kind, arg) {
                    continue;
                }
                let id = RecordId(row.id as u64);
                if row.status == "flagged"
                    && self
                        .last_flag_reason(row.id)?
                        .is_some_and(|r| r.starts_with(CHECK_FAILED))
                {
                    self.retire(id, &format!("{CHECK_FAILED} twice: {}", kind.as_str()))?;
                    report.retired.push((id, format!("{CHECK_FAILED} twice")));
                    row.status = "retired".into();
                    report.rescan = true;
                } else if row.status == "active" {
                    self.set_status(
                        id,
                        RecordStatus::Flagged,
                        ChangeKind::Flagged,
                        &format!("{CHECK_FAILED}: {} {arg}", kind.as_str()),
                    )?;
                    row.status = "flagged".into();
                    report.flagged.push(id);
                }
            }
            if report.rescan
                && let Some(project) = project_id
            {
                self.conn
                    .execute(
                        "UPDATE projects SET manifest_hash = NULL WHERE id = ?1",
                        params![project],
                    )
                    .map_err(backend)?;
            }
        }
        rows.retain(|r| r.status != "retired");

        // Retire records that stopped earning their place. Pinned records stay.
        let mut kept = Vec::new();
        for row in rows {
            let reason = if row.pinned {
                None
            } else if row.confidence < Confidence::RETIRE_BELOW {
                Some("confidence is below the retire threshold".to_string())
            } else if row.feedback.shown >= RETIRE_SHOWN
                && row.feedback.helped == 0
                && row.feedback.misled >= RETIRE_MISLED
            {
                Some(format!(
                    "shown {} times, never helped, misled {} times",
                    row.feedback.shown, row.feedback.misled
                ))
            } else {
                let last = row.recency_at.max(row.last_used_at.unwrap_or(0));
                match half_life_days(row.kind) {
                    Some(half)
                        if row.confidence < STALE_BELOW
                            && (now - last) as f64 > STALE_HALF_LIVES * half * DAY_MS as f64 =>
                    {
                        Some(format!(
                            "no use or confirmation for {} days",
                            (now - last) / DAY_MS
                        ))
                    }
                    _ => None,
                }
            };
            match reason {
                Some(reason) => {
                    let id = RecordId(row.id as u64);
                    self.retire(id, &reason)?;
                    report.retired.push((id, reason));
                }
                None => kept.push(row),
            }
        }

        // Hold the cap: the lowest value records retire first.
        let cap = if project_id.is_some() {
            PROJECT_CAP
        } else {
            GLOBAL_CAP
        };
        // Pinned records count toward the cap but are never the ones retired.
        let mut counted: Vec<&Row> = kept.iter().filter(|r| !r.pinned).collect();
        if kept.len() > cap {
            let value = |r: &Row| {
                let last = r.recency_at.max(r.last_used_at.unwrap_or(0));
                f64::from(r.confidence)
                    * r.feedback.weight()
                    * recency_factor(r.kind, now - last, r.distinct_runs >= CORE_RUNS)
                    * (1.0 + r.evidence as f64).ln()
            };
            counted.sort_by(|a, b| value(a).total_cmp(&value(b)).then(a.id.cmp(&b.id)));
            let over = (kept.len() - cap).min(counted.len());
            let victims: Vec<i64> = counted[..over].iter().map(|r| r.id).collect();
            for id in victims {
                let id = RecordId(id as u64);
                let reason =
                    format!("the store is over its cap of {cap}, and this had the lowest value");
                self.retire(id, &reason)?;
                report.retired.push((id, reason));
                report.capped += 1;
            }
            let retired: std::collections::HashSet<RecordId> =
                report.retired.iter().map(|(id, _)| *id).collect();
            kept.retain(|r| !retired.contains(&RecordId(r.id as u64)));
        }

        report.core = kept.iter().filter(|r| r.distinct_runs >= CORE_RUNS).count() as u32;

        // Make a lesson global when enough projects came to it on their own. One that is
        // doubtful, pinned to its project, or names something of its project stays there.
        if project_id.is_some() {
            let names = self.project_words()?;
            for row in kept.iter().filter(|r| {
                r.kind == crate::RecordKind::Lesson
                    && r.source != "human"
                    && r.status == "active"
                    && !r.pinned
                    && r.distinct_runs >= GLOBAL_AFTER_RUNS
            }) {
                let Some(ckey) = &row.ckey else {
                    continue;
                };
                if has_project_words(&format!("{} {}", row.context, row.note), &names)
                    || sanitize_for_global(&row.note, &names).is_empty()
                    || !self.may_go_global(ckey)?
                {
                    continue;
                }
                let id = RecordId(row.id as u64);
                self.set_scope(id, Scope::Global)?;
                self.set_meta(&format!("{GLOBAL_PREFIX}{}", row.id), MADE_GLOBAL)?;
                report.promoted.push(id);
            }
        }
        // What an older version left waiting for a person is settled by the rule above.
        self.conn
            .execute(
                "DELETE FROM meta WHERE substr(key, 1, length(?1)) = ?1 AND value NOT IN ('applied', 'dismissed')",
                params![GLOBAL_PREFIX],
            )
            .map_err(backend)?;

        // Forget dropped candidate keys past the recurrence window.
        self.conn
            .execute(
                "DELETE FROM meta WHERE key LIKE 'dropped:%' AND CAST(value AS INTEGER) < ?1",
                params![now - RECURRENCE_DAYS * DAY_MS],
            )
            .map_err(backend)?;
        self.set_meta(LAST_TIDY, &now.to_string())?;
        Ok(report)
    }

    /// True when a lesson with this key is active in enough projects, and none of its
    /// copies was made global, turned down, or deleted as a global note before. A person
    /// who moved it back to its project is not overruled.
    fn may_go_global(&self, ckey: &str) -> Result<bool, MemoryError> {
        let (projects, settled): (i64, bool) = self
            .conn
            .query_row(
                "SELECT (SELECT COUNT(DISTINCT project_id) FROM records
                          WHERE ckey = ?1 AND project_id IS NOT NULL AND status = 'active'),
                        EXISTS (SELECT 1 FROM records r JOIN meta m ON m.key = ?2 || r.id
                          WHERE r.ckey = ?1 AND m.value IN ('applied', 'dismissed'))",
                params![ckey, GLOBAL_PREFIX],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(backend)?;
        Ok(projects >= GLOBAL_PROJECTS && !settled && !self.is_tombstoned(None, ckey)?)
    }

    fn last_flag_reason(&self, id: i64) -> Result<Option<String>, MemoryError> {
        self.conn
            .query_row(
                "SELECT reason FROM history WHERE record_id = ?1 AND change = 'flagged' ORDER BY id DESC LIMIT 1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)
    }

    /// Lowercase words that name a project: every project's display name, split on
    /// separators too.
    fn project_words(&self) -> Result<Vec<String>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare("SELECT name FROM projects")
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![], |row| row.get::<_, String>(0))
            .map_err(backend)?;
        let mut out = Vec::new();
        for name in rows {
            let name = name.map_err(backend)?.to_lowercase();
            if name.len() >= 3 {
                out.push(name);
            }
        }
        Ok(out)
    }
}

/// True when a fact's check still holds in the project folder.
fn check_holds(root: &Path, kind: CheckKind, arg: &str) -> bool {
    match kind {
        CheckKind::PathExists => root.join(arg).exists(),
        CheckKind::FileHash => match arg.rsplit_once(':') {
            Some((path, hash)) => std::fs::read(root.join(path))
                .map(|bytes| crate::scan::sha(&bytes) == hash)
                .unwrap_or(false),
            None => false,
        },
        CheckKind::CmdInManifest => match arg.split_once(':') {
            Some((path, needle)) => std::fs::read_to_string(root.join(path))
                .map(|text| text.contains(needle))
                .unwrap_or(false),
            None => false,
        },
    }
}

fn is_absolute_path(token: &str) -> bool {
    token.starts_with('/')
        || token.starts_with('~')
        || token.starts_with("\\\\")
        || (token.len() >= 3
            && token.as_bytes()[1] == b':'
            && token.as_bytes()[0].is_ascii_alphabetic()
            && matches!(token.as_bytes()[2], b'\\' | b'/'))
}

/// True when the text names something only one project has: a path, a module path, or
/// a project's name.
fn has_project_words(text: &str, names: &[String]) -> bool {
    let lower = text.to_lowercase();
    if names.iter().any(|n| lower.contains(n.as_str())) {
        return true;
    }
    text.split_whitespace().any(|t| {
        let t = t.trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | ',' | '.' | '(' | ')'));
        t.contains('/') || t.contains('\\') || t.contains("::")
    })
}

/// Removes absolute paths (which carry user names and host names) and project names
/// before a record can become global (docs/memory-v2.md, safety item 5).
pub fn sanitize_for_global(text: &str, project_names: &[String]) -> String {
    let mut words = Vec::new();
    for token in text.split_whitespace() {
        let bare = token.trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | ',' | '(' | ')'));
        if is_absolute_path(bare) {
            words.push("<path>".to_string());
            continue;
        }
        let lower = bare.to_lowercase();
        if project_names.contains(&lower) {
            words.push("<project>".to_string());
            continue;
        }
        words.push(token.to_string());
    }
    let out = words.join(" ");
    // Keep the token based helpers honest: the sanitized text must still mean something.
    if ckey_tokens(&out).is_empty() {
        return String::new();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Origin, PredictionOutcome, Proposed, RecordKind};

    /// Writes the same lesson in each project, held in two runs. Returns the ids.
    fn lesson_in(store: &mut SqliteStore, projects: &[&str], action: &str) -> Vec<RecordId> {
        let mut ids = Vec::new();
        for project in projects {
            for run in ["r1", "r2"] {
                let placed = store
                    .place(Proposed {
                        run_id: format!("{run}-{project}"),
                        project_id: Some(project.to_string()),
                        game_id: None,
                        target_hash: None,
                        kind: RecordKind::Lesson,
                        origin: Origin::SelfAdmission,
                        topic: None,
                        slot: None,
                        trigger: "working on this machine".into(),
                        action: action.into(),
                        why: None,
                        paths: vec![],
                        check: None,
                        evidence: vec![],
                    })
                    .unwrap();
                if run == "r1" {
                    ids.push(placed.id());
                }
            }
        }
        ids
    }

    fn scope_of(store: &SqliteStore, id: RecordId) -> Scope {
        store.get(id).unwrap().body.scope
    }

    #[test]
    fn the_sweep_settles_what_waited_for_a_person() {
        let mut store = SqliteStore::in_memory().unwrap();
        let everywhere = lesson_in(&mut store, &["p1", "p2", "p3"], "quote paths with spaces");
        let here = lesson_in(&mut store, &["p1"], "read the log tail first")[0];
        // As an older version left them, waiting for a click.
        for id in [everywhere[0], here] {
            let key = format!("{GLOBAL_PREFIX}{}", id.0);
            store.set_meta(&key, "a -> b").unwrap();
        }

        let report = store.sweep(Some("p1"), None).unwrap();
        assert_eq!(report.promoted, [everywhere[0]], "{report:?}");
        assert_eq!(scope_of(&store, everywhere[0]), Scope::Global);
        // One project's lesson stays with it, in use, and nothing waits any more.
        assert_eq!(scope_of(&store, here), Scope::Project("p1".into()));
        assert_eq!(store.get(here).unwrap().status, RecordStatus::Active);
        let rows = store.meta_with_prefix(GLOBAL_PREFIX).unwrap();
        let settled = format!("{GLOBAL_PREFIX}{}", everywhere[0].0);
        assert_eq!(rows, [(settled, MADE_GLOBAL.to_string())]);

        // The copies do not follow it, and a person who moves it back is not overruled.
        assert!(store.sweep(Some("p2"), None).unwrap().promoted.is_empty());
        store
            .set_scope(everywhere[0], Scope::Project("p1".into()))
            .unwrap();
        assert!(store.sweep(Some("p1"), None).unwrap().promoted.is_empty());
    }

    #[test]
    fn a_doubtful_or_turned_down_lesson_does_not_go_global() {
        let projects = ["p1", "p2", "p3"];
        let mut store = SqliteStore::in_memory().unwrap();

        let turned_down = lesson_in(&mut store, &projects, "quote paths with spaces");
        let key = format!("{GLOBAL_PREFIX}{}", turned_down[1].0);
        store.set_meta(&key, "dismissed").unwrap();

        let doubtful = lesson_in(&mut store, &projects, "read the log tail first");
        while store.get(doubtful[0]).unwrap().status == RecordStatus::Active {
            store
                .report_prediction(doubtful[0], PredictionOutcome::Contradicted, vec![])
                .unwrap();
        }
        assert_eq!(
            store.get(doubtful[0]).unwrap().status,
            RecordStatus::Flagged
        );

        let pinned = lesson_in(&mut store, &projects, "close the editor before a rename");
        for id in &pinned {
            store.set_pinned(*id, true).unwrap();
        }
        lesson_in(&mut store, &projects, "run tools/setup.ps1 before anything");

        for project in projects {
            let report = store.sweep(Some(project), None).unwrap();
            assert!(report.promoted.is_empty(), "{project}: {report:?}");
        }
        assert_eq!(store.meta_with_prefix(GLOBAL_PREFIX).unwrap().len(), 1);
    }

    #[test]
    fn cutting_prefers_a_sentence_end_then_a_space() {
        assert_eq!(cut_to("short", 10), "short");
        assert_eq!(
            cut_to("First part ends here. Second part goes on", 30),
            "First part ends here."
        );
        assert_eq!(cut_to("one two three four five", 12), "one two");
    }

    #[test]
    fn the_global_sanitizer_strips_paths_and_project_names() {
        let names = vec!["makingrest".to_string()];
        assert_eq!(
            sanitize_for_global("open C:\\Users\\pat\\x.txt in MakingRest first", &names),
            "open <path> in <project> first"
        );
        assert!(has_project_words("see crates/app", &names));
        assert!(has_project_words("the makingrest build", &names));
        assert!(!has_project_words(
            "PowerShell 5.1 has no && operator",
            &names
        ));
    }
}
