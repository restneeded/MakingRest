//! The tier 1 sweep and the store operations curation shares, from docs/memory-v2.md
//! (curation loop, tier 1, and migration item 4).
//!
//! The sweep runs over one project's records, or over the global records: it normalizes
//! legacy text, merges exact duplicates, re checks facts that carry a check, retires
//! records that stopped earning their place, holds the store under its caps, counts core
//! records, and makes a lesson global once enough projects hold it. Nothing it finds waits
//! for a person. Retiring and superseding keep history. It only deletes a global note that
//! holds nothing but private details.

use crate::sqlite::{backend, half_life_days, insert_evidence, push_history, recency_factor};
use crate::{
    Attempt, CORE_RUNS, ChangeKind, CheckKind, Confidence, Evidence, Feedback, MemoryError,
    MemoryStore, RecordId, RecordStatus, Scope, SqliteStore, canonical_key, ckey_tokens,
    format_attempts, parse_attempts, redact,
};
use regex::{Captures, Regex};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::borrow::Cow;
use std::net::Ipv6Addr;
use std::path::Path;
use std::sync::LazyLock;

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
    /// Retired records with the reason. A global note that was only private details is
    /// purged instead, and is listed here too.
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
    /// caps, with a new canonical key and search entry. Confidence and history stay. The
    /// text of a global record is sanitized like that of a new one, and the change is
    /// refused when nothing of the action is left.
    pub(crate) fn rewrite(
        &mut self,
        id: RecordId,
        trigger: &str,
        action: &str,
        why: Option<&str>,
        reason: &str,
    ) -> Result<(), MemoryError> {
        let names = match self.get(id)?.body.scope {
            Scope::Global => Some(self.project_names()?),
            _ => None,
        };
        let (trigger, action, why) = storable(trigger, action, why, names.as_deref())
            .ok_or_else(|| {
                MemoryError::Backend(
                    "after removing private details and project names nothing is left, so the global note was not changed".into(),
                )
            })?;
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
        reindex(&tx, id)?;
        push_history(&tx, now, id.0 as i64, ChangeKind::Edited, reason, &[])?;
        tx.commit().map_err(backend)
    }

    /// Stores a body that is already in its global form, with a new canonical key and
    /// search entry. Rendered cards are dropped, as they can quote the old text.
    fn store_global(
        &mut self,
        id: RecordId,
        body: &crate::RecordBody,
        reason: &str,
    ) -> Result<(), MemoryError> {
        let now = self.clock.now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "UPDATE records SET context = ?1, note = ?2, why = ?3, error = ?4, attempted_fix = ?5, ckey = ?6, paths = '', check_kind = NULL, check_arg = NULL, tokens = 0, updated_at = ?7 WHERE id = ?8",
            params![
                body.context,
                body.note,
                body.meta.why,
                body.error.as_ref().map(|e| e.as_str()),
                body.attempted_fix,
                canonical_key(&body.context, &body.note),
                now,
                id.0 as i64
            ],
        )
        .map_err(backend)?;
        reindex(&tx, id)?;
        push_history(&tx, now, id.0 as i64, ChangeKind::Edited, reason, &[])?;
        tx.execute("DELETE FROM card_cache", params![])
            .map_err(backend)?;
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
        let what = self.reason_for(id, what)?;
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
        if project_id.is_none() {
            self.clean_globals(&mut report)?;
        }
        let mut rows = self.sweep_rows(project_id)?;

        // Normalize: every record gets a canonical key, and legacy text over the caps
        // is cut at a sentence end and flagged, since a part of it is gone. A later
        // confirmation makes it active again. Global text was cut above, once sanitized.
        for row in &mut rows {
            let long = row.context.chars().count() > TRIGGER_CHARS
                || row.note.chars().count() > ACTION_CHARS;
            if long && !row.fingerprint && project_id.is_some() {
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
                let clean = |text: &str| redact(text).as_str().to_string();
                row.context = cut_to(&clean(&trigger), TRIGGER_CHARS);
                row.note = cut_to(&clean(&action), ACTION_CHARS);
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
            let names = self.project_names()?;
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
                    || !self.may_go_global(ckey)?
                {
                    continue;
                }
                let Some(text) = GlobalText::from(&row.context, &row.note, None, &names) else {
                    continue;
                };
                // The sanitized text can have another key than the project copies, and
                // what was settled for the global note counts for them too.
                let global_ckey = canonical_key(&text.trigger, &text.action);
                if self.global_settled(&global_ckey)? {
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
        let projects: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(DISTINCT project_id) FROM records
                  WHERE ckey = ?1 AND project_id IS NOT NULL AND status = 'active'",
                params![ckey],
                |row| row.get(0),
            )
            .map_err(backend)?;
        Ok(projects >= GLOBAL_PROJECTS && !self.global_settled(ckey)?)
    }

    /// True when a note with this key was made global, turned down, or deleted as a
    /// global note before.
    fn global_settled(&self, ckey: &str) -> Result<bool, MemoryError> {
        let settled: bool = self
            .conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM records r JOIN meta m ON m.key = ?2 || r.id
                  WHERE r.ckey = ?1 AND m.value IN ('applied', 'dismissed'))",
                params![ckey, GLOBAL_PREFIX],
                |row| row.get(0),
            )
            .map_err(backend)?;
        Ok(settled || self.is_tombstoned(None, ckey)?)
    }

    /// Stores the sanitized form of every free text field of a record about to become
    /// global, which both the sweep and a person's scope change go through. A reason that
    /// names something of the project is dropped, as a lesson that does so in its trigger
    /// or action would not be promoted at all. Fails, with the record left as it was,
    /// when nothing of the action is left.
    pub(crate) fn sanitize_record(&mut self, id: RecordId) -> Result<(), MemoryError> {
        let names = self.project_names()?;
        let old = self.get(id)?.body;
        let mut new = old.clone();
        make_body_global(&mut new, &names)?;
        if new.context == old.context
            && new.note == old.note
            && new.meta.why == old.meta.why
            && new.error == old.error
            && new.attempted_fix == old.attempted_fix
        {
            return Ok(());
        }
        self.store_global(id, &new, "sanitized to become global")
    }

    /// A history reason as it may be written for this record. Reasons can quote a run or
    /// a person, so those of a global record are sanitized like its text.
    pub(crate) fn reason_for(&self, id: RecordId, reason: &str) -> Result<String, MemoryError> {
        if self.get(id)?.body.scope != Scope::Global {
            return Ok(reason.to_string());
        }
        let clean = sanitize_for_global(reason, &self.project_names()?);
        Ok(if clean.is_empty() {
            "the reason held only private details".into()
        } else {
            clean
        })
    }

    /// Puts every global record, live or not, in the form a new one is stored in, as an
    /// older version could store private details. One whose note is only private details is
    /// purged, since there is no clean text to keep in its place. A record with nothing
    /// private is only touched when it is live and over the length caps.
    fn clean_globals(&mut self, report: &mut SweepReport) -> Result<(), MemoryError> {
        let names = self.project_names()?;
        let ids: Vec<i64> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, kind FROM records WHERE scope = 'global' ORDER BY id")
                .map_err(backend)?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))
                .map_err(backend)?;
            let mut ids = Vec::new();
            for row in rows {
                let (id, kind) = row.map_err(backend)?;
                if crate::RecordKind::parse(&kind).is_some() {
                    ids.push(id);
                }
            }
            ids
        };
        for id in ids {
            let id = RecordId(id as u64);
            let record = self.get(id)?;
            let old = record.body;
            if only_private(&old.note, &names) {
                self.purge_private(id)?;
                report.retired.push((
                    id,
                    "purged, as the global note held only private details".into(),
                ));
                continue;
            }
            let private = holds_private(&old, &names);
            let live = matches!(record.status, RecordStatus::Active | RecordStatus::Flagged);
            let long = old.context.chars().count() > TRIGGER_CHARS
                || old.note.chars().count() > ACTION_CHARS;
            if !private && !(live && long && old.fingerprint.is_none()) {
                continue;
            }
            let mut new = old.clone();
            if make_body_global(&mut new, &names).is_err() {
                // The note is only stop words, with nothing private in it, so it stays.
                if !private {
                    continue;
                }
                clean_around_note(&mut new, &names);
            }
            if new == old {
                continue;
            }
            let reason = if private {
                "private details were removed from this global note"
            } else {
                "cut to the length caps"
            };
            self.store_global(id, &new, reason)?;
            report.normalized += 1;
            let over = |text: &str, max| sanitize_for_global(text, &names).chars().count() > max;
            if record.status == RecordStatus::Active
                && (over(&old.context, TRIGGER_CHARS) || over(&old.note, ACTION_CHARS))
            {
                self.set_status(
                    id,
                    RecordStatus::Flagged,
                    ChangeKind::Flagged,
                    "the text was cut to fit",
                )?;
                report.flagged.push(id);
            }
        }
        Ok(())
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

    /// Every project's display name, in lowercase. Names under three characters are left
    /// out, since one such as `go` is also an ordinary word.
    pub(crate) fn project_names(&self) -> Result<Vec<String>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare("SELECT name FROM projects")
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![], |row| row.get::<_, String>(0))
            .map_err(backend)?;
        let mut names = Vec::new();
        for name in rows {
            let name = name.map_err(backend)?.to_lowercase();
            if name.len() >= 3 {
                names.push(name);
            }
        }
        Ok(names)
    }
}

/// Copies a record's text to its search entry.
fn reindex(tx: &rusqlite::Transaction<'_>, id: RecordId) -> Result<(), MemoryError> {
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
    Ok(())
}

/// The text of a note as it may be stored globally. Every write of a global note goes
/// through here, so its text is always sanitized whole and only then cut: a cut first could
/// split an address or a secret so that it is no longer recognized.
pub(crate) struct GlobalText {
    pub trigger: String,
    pub action: String,
    pub why: Option<String>,
}

impl GlobalText {
    /// Sanitizes a note's text and cuts it to the length caps. A reason that names
    /// something of a project is dropped. None when nothing of the action is left.
    pub fn from(trigger: &str, action: &str, why: Option<&str>, names: &[String]) -> Option<Self> {
        Some(Self {
            trigger: Self::trigger(trigger, names),
            action: Self::field(action, ACTION_CHARS, names)?,
            why: Self::why(why, names),
        })
    }

    fn field(text: &str, max: usize, names: &[String]) -> Option<String> {
        let clean = sanitize_for_global(text, names);
        (!clean.is_empty()).then(|| cut_to(&clean, max))
    }

    fn trigger(text: &str, names: &[String]) -> String {
        Self::field(text, TRIGGER_CHARS, names).unwrap_or_default()
    }

    fn why(text: Option<&str>, names: &[String]) -> Option<String> {
        text.filter(|w| !has_project_words(w, names))
            .and_then(|w| Self::field(w, WHY_CHARS, names))
    }
}

/// A note's trigger, action, and reason as a rewrite stores them, cut to the length caps.
/// With `global_names` the note is global and is sanitized, else it is only redacted. None
/// when nothing of a global note's action is left.
fn storable(
    trigger: &str,
    action: &str,
    why: Option<&str>,
    global_names: Option<&[String]>,
) -> Option<(String, String, Option<String>)> {
    if let Some(names) = global_names {
        let text = GlobalText::from(trigger, action, why, names)?;
        return Some((text.trigger, text.action, text.why));
    }
    let clean = |text: &str, max| cut_to(redact(text).as_str(), max);
    Some((
        clean(trigger, TRIGGER_CHARS),
        clean(action, ACTION_CHARS),
        why.map(|w| clean(w, WHY_CHARS)),
    ))
}

/// Sanitizes an `attempted_fix` field one attempt at a time, so each stays on its own line
/// with the key that marks a repeat. An attempt with nothing left is dropped. None when
/// no attempt is left.
pub(crate) fn sanitize_attempts(text: &str, names: &[String]) -> Option<String> {
    // A secret can go over several lines, so those are masked in the whole text first.
    let attempts: Vec<Attempt> = parse_attempts(redact(text).as_str())
        .into_iter()
        .map(|a| Attempt {
            description: sanitize_for_global(&a.description, names),
            ..a
        })
        .filter(|a| !a.description.is_empty())
        .collect();
    (!attempts.is_empty()).then(|| format_attempts(&attempts))
}

/// Puts a record's body in the form it may be stored globally: every free text field is
/// sanitized, and the path globs and the check are cleared, as they name files of one
/// project. Fails when nothing of the note is left. New global records and moves to
/// global both follow these rules.
pub(crate) fn make_body_global(
    body: &mut crate::RecordBody,
    names: &[String],
) -> Result<(), MemoryError> {
    let text = GlobalText::from(&body.context, &body.note, None, names).ok_or_else(nothing_left)?;
    body.note = text.action;
    clean_around_note(body, names);
    Ok(())
}

/// The part of `make_body_global` that covers everything but the note.
fn clean_around_note(body: &mut crate::RecordBody, names: &[String]) {
    body.context = GlobalText::trigger(&body.context, names);
    body.meta.why = GlobalText::why(body.meta.why.as_deref(), names);
    body.error = body
        .error
        .as_ref()
        .map(|e| sanitize_for_global(e.as_str(), names))
        .filter(|e| !e.is_empty())
        .map(crate::RedactedText::from_redacted);
    body.attempted_fix = body
        .attempted_fix
        .as_deref()
        .and_then(|fix| sanitize_attempts(fix, names));
    body.meta.paths.clear();
    body.meta.check = None;
}

/// True when a field of the body holds something a global record may not.
fn holds_private(body: &crate::RecordBody, names: &[String]) -> bool {
    let masked = |text: &str| is_masked(text, names);
    masked(&body.context)
        || masked(&body.note)
        || body
            .meta
            .why
            .as_deref()
            .is_some_and(|w| masked(w) || has_project_words(w, names))
        || body.error.as_ref().is_some_and(|e| masked(e.as_str()))
        || body.attempted_fix.as_deref().is_some_and(|fix| {
            // The keys of attempts are left out, as they are when attempts are sanitized.
            redact(fix).as_str() != fix
                || parse_attempts(fix).iter().any(|a| masked(&a.description))
        })
        || !body.meta.paths.is_empty()
        || body.meta.check.is_some()
}

/// The refusal of a global note that has no action once it is sanitized.
pub(crate) fn nothing_left() -> MemoryError {
    MemoryError::Backend(
        "after removing private details and project names nothing is left, so this note stays with its project".into(),
    )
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

/// Account and host names shared by countless machines. They identify nobody, and
/// masking them would garble ordinary prose such as "run it as admin".
const GENERIC_NAMES: &[&str] = &[
    "admin",
    "administrator",
    "default",
    "guest",
    "home",
    "host",
    "localhost",
    "public",
    "root",
    "runner",
    "system",
    "test",
    "ubuntu",
    "user",
    "users",
    "workgroup",
];

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("sanitizer pattern is valid")
}

/// Patterns that always identify a machine, person, or service, applied in order.
static IDENTIFIERS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r#"(?i)\b(?:[a-z][a-z0-9+.-]*://|www\.)[^\s"'`<>|]*[^\s"'`<>|.,;:!?)\]}]"#, "<url>"),
        // The scp form of a git remote, `git@host:owner/repo`.
        (r"[\w.+-]+@[\w-]+(?:\.[\w-]+)*:[\w~/-][\w./~-]*\w", "<url>"),
        (r"[\w.%+-]+@(?:[\w-]+\.)+\p{Alphabetic}{2,}", "<email>"),
        (r"(?i)\b[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\b", "<id>"),
        // A Windows security identifier, which carries the machine's own.
        (r"(?i)\bS-1-5-21(?:-\d+)+\b", "<id>"),
        // PCI and USB device ids, with the instance path that can hold a serial number.
        (
            r"(?i)\b(?:[a-z]+\\)?(?:VID|VEN)_[0-9a-f]{4}&(?:PID|DEV)_[0-9a-f]{4}(?:[\w&\\.#{}-]*\w)?",
            "<id>",
        ),
    ]
    .into_iter()
    .map(|(text, mask)| (pattern(text), mask))
    .collect()
});

/// MAC addresses in the colon, dash, and dotted forms, and longer runs of the same shape.
static MAC: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)\b(?:[0-9a-f]{2}(?::[0-9a-f]{2}){5,}|[0-9a-f]{2}(?:-[0-9a-f]{2}){5,}|[0-9a-f]{4}\.[0-9a-f]{4}\.[0-9a-f]{4})\b",
    )
});

/// A serial number or machine id that is named as one.
static LABELED_ID: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)\b((?:serial(?:[\s_-]?(?:number|no\.?))?|hwid|(?:machine|hardware|device)[\s_-]?id)(?:\s*[:=#]\s*|\s+is\s+|\s+))([a-z0-9][\w-]{4,}\w)",
    )
});

/// Runs that may hold an IPv6 address, with an optional zone and prefix length.
static IPV6_RUN: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"([\w.]*:[\w:.]*)(%[\w-]+)?(/\d{1,3}\b)?"));

/// Dotted numbers, with an optional prefix length.
static DOTTED_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"([vV]?)(\d+(?:\.\d+)+)(/\d{1,2}\b)?"));

/// A path in quotes, which may hold spaces.
static QUOTED_PATH: LazyLock<Regex> = LazyLock::new(|| {
    let start = r"(?:[A-Za-z]:[\\/]|\\\\|/[^\s/*?]|~[\w.-]*[\\/])";
    pattern(&format!(r#""{start}[^"]*"|'{start}[^']*'|`{start}[^`]*`"#))
});

/// An absolute path outside quotes. A drive path goes on over a space when the next word
/// still has a backslash, as in `C:\Users\Pat Doe\x`.
static BARE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"(?x)
        \b[A-Za-z]:[\\/][^\s"`|;]*(?:\s[^\s\\/:"`|;]+\\[^\s"`|;]*)*
        | (?P<before>^|[\s=:,;(\[{"'`>|@]|\s-[A-Za-z])
          (?: \\\\[^\s"`|;]+ | /{1,2}[^\s/*?"'`|;,)][^\s"`|;]*
            | ~[\w.-]*[\\/][^\s"`|;]* | ~[A-Za-z_][\w.-]* )
        "#,
    )
});

static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"<(?:path|project|url|email|ip|id|user|host)>|\[redacted[^\]]*\]"));

/// The names of this machine's user and of the machine itself.
struct LocalNames {
    users: Vec<String>,
    hosts: Vec<String>,
}

static LOCAL_NAMES: LazyLock<LocalNames> = LazyLock::new(|| {
    let var = |name: &str| std::env::var(name).ok();
    // The profile folder can be named differently from the account.
    let folder = |name: &str| {
        let home = var(name)?;
        let leaf = home
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next();
        leaf.map(str::to_string)
    };
    let users = [
        var("USERNAME"),
        var("USER"),
        var("LOGNAME"),
        folder("USERPROFILE"),
        folder("HOME"),
    ];
    // Linux shells often do not export HOSTNAME.
    let file = |path: &str| std::fs::read_to_string(path).ok();
    let mut hosts = vec![
        var("COMPUTERNAME"),
        var("HOSTNAME"),
        var("USERDOMAIN"),
        file("/proc/sys/kernel/hostname"),
        file("/etc/hostname"),
    ];
    let short: Vec<_> = hosts
        .iter()
        .flatten()
        .filter_map(|h| h.trim().split_once('.').map(|(s, _)| Some(s.to_string())))
        .collect();
    hosts.extend(short);
    LocalNames {
        users: identifying(users),
        hosts: identifying(hosts),
    }
});

/// The names that point at one person or machine. A single letter does not, and would
/// match all over ordinary text.
fn identifying(names: impl IntoIterator<Item = Option<String>>) -> Vec<String> {
    names
        .into_iter()
        .flatten()
        .map(|n| n.trim().to_lowercase())
        .filter(|n| n.chars().count() >= 2 && !GENERIC_NAMES.contains(&n.as_str()))
        .collect()
}

/// Removes what ties a note to one person, machine, or project before it can become
/// global (docs/memory-v2.md, safety item 5): secrets, URLs, emails, IP addresses,
/// hardware ids, this machine's user and host names, project names, and absolute paths.
/// Each is replaced by a short placeholder so the rest of the note keeps its meaning. A
/// note with nothing else in it becomes empty. Best effort, like `redact`.
pub fn sanitize_for_global(text: &str, project_names: &[String]) -> String {
    sanitize_with(text, project_names, &LOCAL_NAMES)
}

fn sanitize_with(text: &str, project_names: &[String], local: &LocalNames) -> String {
    let out = mask_private(text, project_names, local);
    // The sanitized text must still mean something without its placeholders.
    if ckey_tokens(&PLACEHOLDER.replace_all(&out, " ")).is_empty() {
        return String::new();
    }
    out
}

/// True when the text has private details and nothing else is left without them.
fn only_private(text: &str, project_names: &[String]) -> bool {
    sanitize_for_global(text, project_names).is_empty() && is_masked(text, project_names)
}

/// True when sanitizing changes more of the text than its spacing.
fn is_masked(text: &str, project_names: &[String]) -> bool {
    mask_private(text, project_names, &LOCAL_NAMES)
        != text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text on one line, with each private detail replaced by its placeholder.
fn mask_private(text: &str, project_names: &[String], local: &LocalNames) -> String {
    let mut out = redact(text).as_str().to_string();
    for (pattern, mask) in IDENTIFIERS.iter() {
        out = pattern.replace_all(&out, *mask).into_owned();
    }
    out = mask_ips_and_macs(&out);
    out = LABELED_ID
        .replace_all(&out, |c: &Captures| {
            // "serial number changes" is prose; an id has a digit in it.
            if c[2].contains(|d: char| d.is_ascii_digit()) {
                format!("{}<id>", &c[1])
            } else {
                c[0].to_string()
            }
        })
        .into_owned();
    // Names go before paths, so a folder named after a user with a space in the name is
    // one word by the time the path is matched.
    out = mask_names(&out, project_names, local);
    out = QUOTED_PATH.replace_all(&out, "<path>").into_owned();
    out = BARE_PATH
        .replace_all(&out, |c: &Captures| {
            let before = c.name("before").map_or("", |m| m.as_str());
            let path = c[0].trim_end_matches(['.', ',', ':', ')', ']', '}', '\'', '!', '?']);
            format!("{before}<path>{}", &c[0][path.len()..])
        })
        .into_owned();
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn mask_ips_and_macs(text: &str) -> String {
    let out = IPV6_RUN.replace_all(text, |c: &Captures| {
        let run = c[1].trim_end_matches('.');
        let dots = &c[1][run.len()..];
        // The address can follow a label, as in `addr:fe80::1`, or end a clause with a colon.
        let label = run
            .split_once(':')
            .filter(|(_, rest)| !rest.starts_with(':'))
            .map_or(0, |(label, _)| label.len() + 1);
        for start in [0, label] {
            let rest = &run[start..];
            if is_ipv6(rest) {
                return format!("{}<ip>{dots}", &run[..start]);
            }
            if let Some(address) = rest.strip_suffix(':')
                && is_ipv6(address)
            {
                return format!("{}<ip>:{dots}", &run[..start]);
            }
        }
        c[0].to_string()
    });
    let out = MAC.replace_all(&out, "<id>");
    DOTTED_NUMBER
        .replace_all(&out, |c: &Captures| {
            let parts: Vec<&str> = c[2].split('.').collect();
            let address = parts.len() == 4
                && parts
                    .iter()
                    .all(|p| p.len() <= 3 && p.parse::<u16>().is_ok_and(|n| n <= 255));
            // `v1.2.3.4` says that it is a version.
            if address && c[1].is_empty() {
                "<ip>".to_string()
            } else {
                c[0].to_string()
            }
        })
        .into_owned()
}

/// True for an IPv6 address. Code such as `a::b` parses as one too, so a short one needs
/// a digit.
fn is_ipv6(text: &str) -> bool {
    text.parse::<Ipv6Addr>().is_ok()
        && (text.contains(|c: char| c.is_ascii_digit())
            || text.split(':').filter(|g| !g.is_empty()).count() >= 3)
}

/// Masks project, user, and host names that stand as words of their own.
fn mask_names(text: &str, project_names: &[String], local: &LocalNames) -> String {
    let mut names: Vec<(&str, &str)> = Vec::new();
    for (group, mask) in [
        (project_names, "<project>"),
        (local.users.as_slice(), "<user>"),
        (local.hosts.as_slice(), "<host>"),
    ] {
        names.extend(group.iter().map(|n| (n.trim(), mask)));
    }
    names.retain(|(name, _)| !name.is_empty());
    if names.is_empty() {
        return text.to_string();
    }
    // The longest first, so a name inside another does not leave half of it behind.
    names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    let any: Vec<String> = names.iter().map(|(n, _)| regex::escape(n)).collect();
    // Placeholders match first, so a project named "path" does not break them.
    let Ok(pattern) = Regex::new(&format!("{}|(?i:{})", PLACEHOLDER.as_str(), any.join("|")))
    else {
        return String::new();
    };
    pattern
        .replace_all(text, |c: &Captures| {
            let found = c.get(0).expect("group 0 always matches");
            let inside_word = text[..found.start()].ends_with(char::is_alphanumeric)
                || text[found.end()..].starts_with(char::is_alphanumeric);
            let lower = found.as_str().to_lowercase();
            let mask = names.iter().find(|(n, _)| n.to_lowercase() == lower);
            match mask {
                Some((_, mask)) if !inside_word => Cow::Borrowed(*mask),
                _ => Cow::Owned(found.as_str().to_string()),
            }
        })
        .into_owned()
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

    fn clean(text: &str) -> String {
        let local = LocalNames {
            users: vec!["pat doe".into(), "pdoe".into()],
            hosts: vec!["desktop-7qx".into()],
        };
        let out = sanitize_with(text, &["makingrest".to_string()], &local);
        assert_eq!(
            sanitize_with(&out, &["makingrest".to_string()], &local),
            out,
            "a second pass changes nothing"
        );
        out
    }

    #[test]
    fn the_global_sanitizer_masks_secrets() {
        let key = format!("sk-proj-{}", "a1B2c3D4".repeat(4));
        assert_eq!(
            clean(&format!("send {key} in the header")),
            "send [redacted] in the header"
        );
        for (text, secret) in [
            ("set password=hunter2x before login", "hunter2x"),
            ("set API_KEY: \"abcd1234\" before the call", "abcd1234"),
            ("pass --token zq9Lm3Xp7 to the tool", "zq9Lm3Xp7"),
            ("client_secret=s3cr3tvalue goes in the body", "s3cr3tvalue"),
        ] {
            let out = clean(text);
            assert!(!out.contains(secret) && out.contains("[redacted]"), "{out}");
        }
    }

    #[test]
    fn the_global_sanitizer_masks_urls_and_emails() {
        for (text, want) in [
            (
                "fetch https://pat:pw12345@git.corp.example/x?k=1, then build",
                "fetch <url>, then build",
            ),
            (
                "clone git@git.corp.example:team/repo.git first",
                "clone <url> first",
            ),
            ("mail pat.doe+ci@corp.example.com.", "mail <email>."),
            (
                "pin serde@1.0.2 in the lock file",
                "pin serde@1.0.2 in the lock file",
            ),
        ] {
            assert_eq!(clean(text), want);
        }
    }

    #[test]
    fn the_global_sanitizer_masks_ip_addresses() {
        for (text, want) in [
            ("ping 192.168.1.20.", "ping <ip>."),
            (
                "connect to 10.0.0.5:8080 again",
                "connect to <ip>:8080 again",
            ),
            (
                "allow 10.0.0.0/8 in the firewall",
                "allow <ip> in the firewall",
            ),
            ("bind [2001:db8::1]:443 first", "bind [<ip>]:443 first"),
            (
                "ping fe80::1ff:fe23:4567:890a%eth0 twice",
                "ping <ip> twice",
            ),
            (
                "route addr:2001:db8::/32, then retry",
                "route addr:<ip>, then retry",
            ),
            ("mapped ::ffff:192.168.1.1 fails", "mapped <ip> fails"),
        ] {
            assert_eq!(clean(text), want);
        }
    }

    #[test]
    fn the_global_sanitizer_masks_hardware_ids() {
        for (text, want) in [
            ("wake 00:1A:2b:3c:4D:5e first", "wake <id> first"),
            ("wake 00-1A-2B-3C-4D-5E first", "wake <id> first"),
            ("wake 001a.2b3c.4d5e first", "wake <id> first"),
            (
                "machine 4c4c4544-0042-3510-8052-b4c04f4a3232 boots slowly",
                "machine <id> boots slowly",
            ),
            (
                "account S-1-5-21-1004336348-1177238915-682003330-1001 lacks access",
                "account <id> lacks access",
            ),
            (
                "reset USB\\VID_046D&PID_C52B\\5&2a7d3c1&0&2 when input stops",
                "reset <id> when input stops",
            ),
            (
                "serial number: 5CD1234XYZ fails",
                "serial number: <id> fails",
            ),
        ] {
            assert_eq!(clean(text), want);
        }
    }

    #[test]
    fn the_global_sanitizer_masks_paths_and_local_names() {
        for (text, want) in [
            (
                "open \"C:\\Program Files\\Acme Tool\\a.exe\" first",
                "open <path> first",
            ),
            (
                "open C:\\Users\\Jo Smith\\notes.txt, then stop",
                "open <path>, then stop",
            ),
            ("open C:\\Users\\Pat Doe first", "open <path> first"),
            (
                "set out=D:/work/x.txt for the build",
                "set out=<path> for the build",
            ),
            ("copy \\\\nas01\\share\\x locally", "copy <path> locally"),
            ("read /home/someone/.config/app.toml.", "read <path>."),
            (
                "compile with -I/home/someone/include",
                "compile with -I<path>",
            ),
            ("look in ~/src for it", "look in <path> for it"),
            (
                "log in as PDOE on desktop-7qx.",
                "log in as <user> on <host>.",
            ),
            (
                "the DESKTOP-7QX\\pdoe account is locked",
                "the <host>\\<user> account is locked",
            ),
            (
                "build makingrest-memory, not MakingRest.",
                "build <project>-memory, not <project>.",
            ),
        ] {
            assert_eq!(clean(text), want);
        }
    }

    #[test]
    fn the_global_sanitizer_uses_this_machines_names() {
        for name in LOCAL_NAMES.users.iter().chain(&LOCAL_NAMES.hosts) {
            let out = sanitize_for_global(&format!("log in to {name} before the build"), &[]);
            assert!(!out.to_lowercase().contains(name.as_str()), "{out}");
            assert!(out.ends_with("before the build"), "{out}");
        }
        let kept = identifying(["Admin", "root", "x", " Pat ", ""].map(|n| Some(n.to_string())));
        assert_eq!(kept, ["pat"]);
    }

    #[test]
    fn the_global_sanitizer_keeps_ordinary_lessons() {
        for text in [
            "PowerShell 5.1 has no && operator, so chain commands with ;",
            "run cargo fmt before cargo clippy; CI rejects unformatted code",
            "call std::fmt::Write or a::b, not Vec::new, at 12:30:45",
            "driver v1.2.3.4 needs Windows 10.0.26100.1 and/or a restart",
            "rotate the API token when login fails, and run it as admin",
            "the serial number changes after a reset, wait ~5 seconds",
        ] {
            assert_eq!(clean(text), text);
        }
        // Placeholders alone say nothing.
        assert_eq!(clean("C:\\Users\\pdoe\\x.txt 10.0.0.5"), "");
    }

    #[test]
    fn a_lesson_made_global_is_stored_sanitized() {
        let mut store = SqliteStore::in_memory().unwrap();
        let raw = "retry the upload to 10.20.30.40 as ops@corp.example.com when nic 00:1a:2b:3c:4d:5e resets";
        let projects = ["p1", "p2", "p3", "p4"];
        let ids = lesson_in(&mut store, &projects, raw);
        store
            .conn
            .execute(
                "UPDATE records SET context = 'uploading from 10.20.30.41', why = 'the switch at 10.20.30.42 drops idle links', error = 'timeout from 10.20.30.43', attempted_fix = 'pinged 10.20.30.44'",
                [],
            )
            .unwrap();

        let report = store.sweep(Some("p1"), None).unwrap();
        assert_eq!(report.promoted, [ids[0]], "{report:?}");
        let body = store.get(ids[0]).unwrap().body;
        assert_eq!(body.scope, Scope::Global);
        assert_eq!(
            body.note,
            "retry the upload to <ip> as <email> when nic <id> resets"
        );
        assert_eq!(body.context, "uploading from <ip>");
        assert_eq!(
            body.meta.why.as_deref(),
            Some("the switch at <ip> drops idle links")
        );
        assert_eq!(body.error.unwrap().as_str(), "timeout from <ip>");
        assert_eq!(body.attempted_fix.as_deref(), Some("pinged <ip>"));
        // The search index holds the same text, not the raw one.
        let indexed: String = store
            .conn
            .query_row(
                "SELECT context || note || why || error FROM records_fts WHERE rowid = ?1",
                params![ids[0].0 as i64],
                |row| row.get(0),
            )
            .unwrap();
        for raw in ["10.20.30", "corp.example", "00:1a"] {
            assert!(!indexed.contains(raw), "{indexed}");
        }
        // The other projects' copies keep their text and do not follow it, though the
        // sanitized note has its own key.
        assert_eq!(store.get(ids[1]).unwrap().body.note, raw);
        assert!(store.sweep(Some("p2"), None).unwrap().promoted.is_empty());
        // Nor do they once a person moves it back.
        store
            .set_scope(ids[0], Scope::Project("p1".into()))
            .unwrap();
        assert!(store.sweep(Some("p2"), None).unwrap().promoted.is_empty());
    }
}
