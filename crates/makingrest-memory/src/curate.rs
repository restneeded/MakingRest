//! Curation, from docs/memory-v2.md (curation loop, tier 1, and contradictions).
//!
//! The candidate pass turns a run's candidates into records. For each candidate it looks
//! for the same canonical key, then the same slot, then near neighbors in full text
//! search. A near duplicate merges, opposite advice is settled by confidence, a related
//! record is linked and queued for reflection, and a new candidate is promoted only when
//! one of the promotion rules holds. The sweep is in `tidy.rs`.

use crate::candidates::{Candidate, CandidateState};
use crate::sqlite::{backend, game_id_of, project_id_of};
use crate::{
    CheckKind, Confidence, Evidence, FixOutcome, MemoryError, MemoryStore, NEAR_DUPLICATE_JACCARD,
    Origin, PlatformTag, PredictionOutcome, RecordBody, RecordId, RecordKind, RecordMeta,
    RecordStatus, Scope, Source, SqliteStore, ckey_tokens, token_jaccard, trigram_jaccard,
};
use regex::Regex;
use rusqlite::{OptionalExtension, params};
use std::collections::BTreeSet;
use std::sync::LazyLock;

/// A candidate at or above this weight is promoted on its own. From docs/memory-v2.md.
pub const PROMOTE_WEIGHT: f64 = 0.7;
/// Steps that must see a candidate before it is promoted without enough weight.
pub const PROMOTE_STEPS: usize = 2;
/// Starting confidence of a scan fact. From docs/memory-v2.md.
pub const SCAN_CONFIDENCE: f32 = 0.7;
/// Similarity from here up to `NEAR_DUPLICATE_JACCARD` means related: the two are
/// linked and the pair is queued for reflection. From docs/memory-v2.md, tier 1.
pub const RELATED_JACCARD: f64 = 0.6;
/// Full text neighbors looked at per candidate. From docs/memory-v2.md, tier 1.
pub const NEIGHBORS: i64 = 20;
/// Opposite advice: the more confident record stays active only if it leads by this.
pub const OPPOSITE_LEAD: f32 = 0.2;
/// Tier 1 runs early in a run once the uncurated candidates weigh this much in total.
pub const EARLY_CURATION_WEIGHT: f64 = 6.0;
/// A win is linked to an open failure when this share of the failure's trigger words
/// are in the win's trigger.
pub const WIN_FAILURE_OVERLAP: f64 = 0.8;
/// Part of identifier like tokens (with `_`, `::`, `.`, `-` inside, or camel case)
/// at which character trigrams are used next to word tokens.
const IDENTIFIER_SHARE: f64 = 0.5;

/// Which tier 1 pass this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    /// During a run: a check passed, a compaction is coming, or the candidates weigh
    /// enough. Weak candidates wait, and slot values wait for the run's outcome.
    Checkpoint,
    /// At run end. `verified` says whether every check passed.
    RunEnd { verified: bool },
}

static NEGATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(never|not|don't|dont|do not|does not|avoid|no longer|stop)\b").unwrap()
});

/// True when the text advises against something.
pub fn is_negated(text: &str) -> bool {
    NEGATION.is_match(text)
}

fn without_negation(text: &str) -> String {
    NEGATION.replace_all(text, " ").into_owned()
}

fn identifier_heavy(text: &str) -> bool {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }
    let ids = tokens
        .iter()
        .filter(|t| {
            let t = t.trim_matches(|c: char| !c.is_alphanumeric());
            t.contains('_')
                || t.contains("::")
                || t.trim_end_matches('.').contains('.')
                || (t.contains('-') && !t.starts_with('-'))
                || t.chars().skip(1).any(|c| c.is_uppercase())
                    && t.chars().any(|c| c.is_lowercase())
        })
        .count();
    ids as f64 / tokens.len() as f64 >= IDENTIFIER_SHARE
}

/// How alike two notes are, from 0.0 to 1.0, ignoring negation words: token set Jaccard,
/// or character trigram Jaccard when either is mostly identifiers and that is higher.
pub fn similarity(a: &str, b: &str) -> f64 {
    let (a, b) = (without_negation(a), without_negation(b));
    let tokens = token_jaccard(&a, &b);
    if identifier_heavy(&a) || identifier_heavy(&b) {
        tokens.max(trigram_jaccard(&a, &b))
    } else {
        tokens
    }
}

/// A live record near a candidate.
#[derive(Debug, Clone)]
struct Neighbor {
    id: RecordId,
    action: String,
    confidence: f32,
    person: bool,
    similarity: f64,
}

/// What a tier 1 candidate pass did with a run's candidates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromotionReport {
    /// (candidate id, record id) for each candidate that became a new record.
    pub promoted: Vec<(i64, RecordId)>,
    /// (candidate id, record id) for each candidate folded into an existing record.
    pub merged: Vec<(i64, RecordId)>,
    /// Candidates that did not qualify, or lost a contradiction.
    pub dropped: Vec<i64>,
    /// Records replaced by a newer value for the same slot.
    pub superseded: Vec<RecordId>,
    /// Records flagged by a contradiction or by a win that fixes them.
    pub flagged: Vec<RecordId>,
    /// Related pairs (0.6 to 0.8 alike), linked and queued for reflection.
    pub related: Vec<(RecordId, RecordId)>,
    /// Pairs left in conflict, both flagged, for the next outcome or reflection.
    pub conflicts: Vec<(RecordId, RecordId)>,
    /// Weak candidates dropped at run end. They stay in the table until the caller
    /// removes the run's candidates, so reflection can still read them.
    pub weak: Vec<i64>,
}

impl PromotionReport {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// How a slot value or opposite advice was settled.
enum Settled {
    /// The candidate lost or was absorbed. No record was written.
    Dropped,
    /// The candidate was written as a record.
    Placed(Placed),
}

/// A record to write from a candidate or the scan, before the store decides whether it
/// is new, a repeat, or a new value for a slot.
#[derive(Debug, Clone, PartialEq)]
pub struct Proposed {
    pub run_id: String,
    pub project_id: Option<String>,
    /// The game scope, when the record belongs to a game.
    pub game_id: Option<String>,
    pub target_hash: Option<String>,
    pub kind: RecordKind,
    pub origin: Origin,
    pub topic: Option<crate::Topic>,
    pub slot: Option<String>,
    pub trigger: String,
    pub action: String,
    pub why: Option<String>,
    pub paths: Vec<String>,
    pub check: Option<(CheckKind, String)>,
    pub evidence: Vec<Evidence>,
}

/// What happened to a proposed record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placed {
    New(RecordId),
    Confirmed(RecordId),
    /// A new record that replaced an older value for its slot.
    Replaced {
        new: RecordId,
        old: RecordId,
    },
}

impl Placed {
    pub fn id(self) -> RecordId {
        match self {
            Placed::New(id) | Placed::Confirmed(id) | Placed::Replaced { new: id, .. } => id,
        }
    }
}

fn source_for(origin: Origin) -> Source {
    match origin {
        Origin::UserCorrection => Source::Human,
        Origin::SelfAdmission | Origin::Note | Origin::Decision => Source::Model,
        _ => Source::Runtime,
    }
}

fn platforms_for(kind: RecordKind) -> Vec<PlatformTag> {
    match kind {
        RecordKind::Failure | RecordKind::Lesson | RecordKind::Mistake | RecordKind::Win => {
            vec![PlatformTag::current()]
        }
        RecordKind::Fact | RecordKind::Preference | RecordKind::Decision => vec![],
    }
}

impl SqliteStore {
    fn live_record_where(
        &self,
        column: &str,
        project_id: Option<&str>,
        game_id: Option<&str>,
        value: &str,
    ) -> Result<Option<RecordId>, MemoryError> {
        let sql = format!(
            "SELECT id FROM records WHERE project_id IS ?1 AND game_id IS ?2 AND {column} = ?3 AND status IN ('active', 'flagged') ORDER BY id DESC LIMIT 1"
        );
        let id: Option<i64> = self
            .conn
            .query_row(&sql, params![project_id, game_id, value], |row| row.get(0))
            .optional()
            .map_err(backend)?;
        Ok(id.map(|id| RecordId(id as u64)))
    }

    /// Counts a run for a record the first time that run is seen on it.
    fn note_run(&mut self, id: RecordId, run_id: &str) -> Result<(), MemoryError> {
        let seen: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM evidence WHERE record_id = ?1 AND kind = 'run' AND value = ?2",
                params![id.0 as i64, run_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)?;
        if seen.is_none() {
            self.conn
                .execute(
                    "UPDATE records SET distinct_runs = distinct_runs + 1 WHERE id = ?1",
                    params![id.0 as i64],
                )
                .map_err(backend)?;
        }
        Ok(())
    }

    /// Writes a proposed record, or confirms the live record that already says the same
    /// thing, or replaces the live record that holds another value for the same slot.
    pub fn place(&mut self, proposed: Proposed) -> Result<Placed, MemoryError> {
        let ckey = crate::canonical_key(
            crate::redact(&proposed.trigger).as_str(),
            crate::redact(&proposed.action).as_str(),
        );
        let project = proposed.project_id.as_deref();
        let game = proposed.game_id.as_deref();
        let mut evidence = proposed.evidence.clone();
        let run = Evidence::Run(proposed.run_id.clone());
        if !evidence.contains(&run) {
            evidence.push(run);
        }
        if let Some(existing) = self.live_record_where("ckey", project, game, &ckey)? {
            self.note_run(existing, &proposed.run_id)?;
            self.report_prediction(existing, PredictionOutcome::Confirmed, evidence)?;
            return Ok(Placed::Confirmed(existing));
        }
        let old_slot = match &proposed.slot {
            Some(slot) => self.live_record_where("slot", project, game, slot)?,
            None => None,
        };
        let scope = match (&proposed.game_id, &proposed.project_id) {
            (Some(id), _) => Scope::Game(id.clone()),
            (None, Some(id)) => Scope::Project(id.clone()),
            (None, None) => Scope::Global,
        };
        debug_assert_eq!(project_id_of(&scope), project);
        debug_assert_eq!(game_id_of(&scope), game);
        let body = RecordBody {
            kind: proposed.kind,
            source: source_for(proposed.origin),
            scope,
            platforms: platforms_for(proposed.kind),
            fingerprint: None,
            context: crate::redact(&proposed.trigger).as_str().to_string(),
            error: None,
            note: crate::redact(&proposed.action).as_str().to_string(),
            attempted_fix: None,
            outcome: if proposed.kind == RecordKind::Win {
                FixOutcome::Worked
            } else {
                FixOutcome::Untried
            },
            evidence,
            linked: old_slot.into_iter().collect(),
            meta: RecordMeta {
                origin: proposed.origin,
                topic: proposed.topic,
                slot: proposed.slot.clone(),
                why: proposed.why.clone(),
                paths: proposed.paths.clone(),
                check: proposed.check.clone(),
                game_id: proposed.game_id.clone(),
                target_hash: proposed.target_hash.clone(),
            },
        };
        let confidence = if proposed.origin == Origin::Scan {
            Confidence::new(SCAN_CONFIDENCE)
        } else {
            Confidence::for_source(body.source)
        };
        let id = self.record_with_confidence(body, confidence)?;
        self.conn
            .execute(
                "UPDATE records SET distinct_runs = 1 WHERE id = ?1",
                params![id.0 as i64],
            )
            .map_err(backend)?;
        match old_slot {
            Some(old) => {
                let slot = proposed.slot.as_deref().unwrap_or("");
                self.supersede(
                    old,
                    id,
                    &format!("a newer value for {slot} came from run {}", proposed.run_id),
                )?;
                Ok(Placed::Replaced { new: id, old })
            }
            None => Ok(Placed::New(id)),
        }
    }

    /// Folds a candidate into the live record that says the same thing. The record is
    /// confirmed once per run; later repeats in the same run only add evidence.
    fn merge_candidate_into(
        &mut self,
        id: RecordId,
        candidate: &Candidate,
    ) -> Result<(), MemoryError> {
        let run_id = &candidate.body.run_id;
        let mut evidence = candidate.body.evidence.clone();
        evidence.push(Evidence::Run(run_id.clone()));
        let new_run: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM evidence WHERE record_id = ?1 AND kind = 'run' AND value = ?2",
                params![id.0 as i64, run_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)?;
        if new_run.is_none() {
            self.note_run(id, run_id)?;
            self.report_prediction(id, PredictionOutcome::Confirmed, evidence)?;
        } else {
            self.add_evidence(id, evidence)?;
        }
        self.touch(id)
    }

    /// Live records near `text` in the same project, plus global ones, by full text
    /// search, with their similarity to `text`.
    fn neighbors(
        &self,
        project_id: Option<&str>,
        game_id: Option<&str>,
        text: &str,
    ) -> Result<Vec<Neighbor>, MemoryError> {
        let terms: BTreeSet<String> = ckey_tokens(text).into_iter().collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        // Prefix terms, so "commit" also finds "committing" and the stems still match.
        let expr = terms
            .iter()
            .map(|t| format!("\"{}\"*", t.replace('"', "")))
            .collect::<Vec<_>>()
            .join(" OR ");
        let mut stmt = self
            .conn
            .prepare(
                "SELECT r.id, r.context, r.note, r.confidence, r.pinned, r.source FROM records_fts f JOIN records r ON r.id = f.rowid WHERE records_fts MATCH ?1 AND r.status IN ('active', 'flagged') AND ((?2 IS NOT NULL AND r.project_id = ?2) OR (?3 IS NOT NULL AND r.game_id = ?3) OR r.scope = 'global') ORDER BY f.rank LIMIT ?4",
            )
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![expr, project_id, game_id, NEIGHBORS], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, f64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .map_err(backend)?;
        let mut out = Vec::new();
        for row in rows {
            let (id, context, note, confidence, pinned, source) = row.map_err(backend)?;
            out.push(Neighbor {
                id: RecordId(id as u64),
                similarity: similarity(text, &format!("{context} {note}")),
                action: note,
                confidence: confidence as f32,
                person: pinned != 0 || source == Source::Human.as_str(),
            });
        }
        out.sort_by(|a, b| b.similarity.total_cmp(&a.similarity));
        Ok(out)
    }

    fn proposed_from(candidate: &Candidate) -> Proposed {
        let body = &candidate.body;
        Proposed {
            run_id: body.run_id.clone(),
            project_id: body.project_id.clone(),
            game_id: body.game_id.clone(),
            target_hash: body.target_hash.clone(),
            kind: body.kind,
            origin: body.origin,
            topic: body.topic,
            slot: body.slot.clone(),
            trigger: body.trigger.clone(),
            action: body.action.clone(),
            why: body.why.clone(),
            paths: body.paths.clone(),
            check: None,
            evidence: body.evidence.clone(),
        }
    }

    fn flag(
        &mut self,
        id: RecordId,
        reason: &str,
        report: &mut PromotionReport,
    ) -> Result<(), MemoryError> {
        if self.get(id)?.status == RecordStatus::Active {
            self.set_status(
                id,
                RecordStatus::Flagged,
                crate::ChangeKind::Flagged,
                reason,
            )?;
        }
        if !report.flagged.contains(&id) {
            report.flagged.push(id);
        }
        Ok(())
    }

    /// Contradictions rule 1: the value that last succeeded in a verified run wins. If
    /// neither is verified both are flagged. A person's value wins over the first
    /// observation against it.
    fn settle_slot(
        &mut self,
        old: RecordId,
        candidate: &Candidate,
        verified: bool,
        report: &mut PromotionReport,
    ) -> Result<Settled, MemoryError> {
        let record = self.get(old)?;
        let slot = candidate.body.slot.clone().unwrap_or_default();
        let what = format!("{slot} was seen as `{}`", candidate.body.action);
        if record.pinned || record.body.source == Source::Human {
            if self.person_contradicted(old, &candidate.body.run_id, &what)? {
                report.flagged.push(old);
            }
            return Ok(Settled::Dropped);
        }
        if verified {
            return Ok(Settled::Placed(self.place(Self::proposed_from(candidate))?));
        }
        if self.record_verified(old)? {
            return Ok(Settled::Dropped);
        }
        let new = self.place_beside(Self::proposed_from(candidate))?;
        self.add_link(new, old)?;
        let reason = format!("{slot} has two values and neither came from a verified run");
        self.flag(new, &reason, report)?;
        self.flag(old, &reason, report)?;
        report.conflicts.push((new, old));
        Ok(Settled::Placed(Placed::New(new)))
    }

    /// Contradictions rule 2: opposite advice. The more confident side stays active if
    /// it leads by `OPPOSITE_LEAD`; otherwise both are flagged.
    fn settle_opposite(
        &mut self,
        neighbor: &Neighbor,
        candidate: &Candidate,
        report: &mut PromotionReport,
    ) -> Result<Settled, MemoryError> {
        if neighbor.person {
            let what = format!("advice the other way: `{}`", candidate.body.action);
            if self.person_contradicted(neighbor.id, &candidate.body.run_id, &what)? {
                report.flagged.push(neighbor.id);
            }
            return Ok(Settled::Dropped);
        }
        let mine = if candidate.body.origin == Origin::Scan {
            SCAN_CONFIDENCE
        } else {
            Confidence::for_source(source_for(candidate.body.origin)).value()
        };
        if neighbor.confidence - mine >= OPPOSITE_LEAD {
            return Ok(Settled::Dropped);
        }
        let placed = self.place_beside(Self::proposed_from(candidate))?;
        self.add_link(placed, neighbor.id)?;
        if mine - neighbor.confidence >= OPPOSITE_LEAD {
            self.flag(
                neighbor.id,
                &format!("contradicted by {placed}, which is more confident"),
                report,
            )?;
        } else {
            let reason = "opposite advice for the same trigger at similar confidence";
            self.flag(placed, reason, report)?;
            self.flag(neighbor.id, reason, report)?;
            report.conflicts.push((placed, neighbor.id));
        }
        Ok(Settled::Placed(Placed::New(placed)))
    }

    /// Writes a proposed record without touching a record that holds its slot.
    fn place_beside(&mut self, mut proposed: Proposed) -> Result<RecordId, MemoryError> {
        let slot = proposed.slot.take();
        let placed = self.place(proposed)?;
        let id = placed.id();
        if let Some(slot) = slot {
            self.conn
                .execute(
                    "UPDATE records SET slot = ?1 WHERE id = ?2",
                    params![slot, id.0 as i64],
                )
                .map_err(backend)?;
        }
        Ok(id)
    }

    /// Contradictions rule 3: a win whose trigger matches an open failure is linked to
    /// it, and the failure is flagged for retrieval. Its history stays, because it may
    /// still happen without the fix.
    fn link_win_to_failures(
        &mut self,
        win: RecordId,
        report: &mut PromotionReport,
    ) -> Result<(), MemoryError> {
        let record = self.get(win)?;
        let trigger: BTreeSet<String> = ckey_tokens(&record.body.context).into_iter().collect();
        let ids = self.ids(
            "SELECT id FROM records WHERE kind = 'failure' AND status = 'active' AND project_id IS ?1 AND game_id IS ?2",
            params![record.project_id, record.game_id],
        )?;
        for id in ids {
            let failure = self.get(RecordId(id as u64))?;
            let words: BTreeSet<String> = ckey_tokens(&failure.body.context).into_iter().collect();
            if words.is_empty() {
                continue;
            }
            let shared = words.intersection(&trigger).count() as f64 / words.len() as f64;
            if shared >= WIN_FAILURE_OVERLAP {
                self.add_link(failure.id, win)?;
                self.flag(
                    failure.id,
                    &format!(
                        "{win} records a fix that worked; this failure may still happen without it"
                    ),
                    report,
                )?;
            }
        }
        Ok(())
    }

    /// The total weight of a run's candidates that no pass has curated yet.
    pub fn uncurated_weight(&self, run_id: &str) -> Result<f64, MemoryError> {
        self.conn
            .query_row(
                "SELECT COALESCE(SUM(weight), 0) FROM candidates WHERE run_id = ?1 AND state = 'new'",
                params![run_id],
                |row| row.get(0),
            )
            .map_err(backend)
    }

    /// The tier 1 candidate pass (docs/memory-v2.md, tier 1, steps 1 to 5). At run end
    /// weak candidates are dropped, and their keys are remembered so that the same
    /// signal in a later run counts as recurring. The caller removes the candidates once
    /// it has logged the outcome.
    pub fn curate_candidates(
        &mut self,
        run_id: &str,
        pass: Pass,
    ) -> Result<PromotionReport, MemoryError> {
        let (run_end, verified) = match pass {
            Pass::Checkpoint => (false, false),
            Pass::RunEnd { verified } => (true, verified),
        };
        if verified {
            self.mark_run_verified(run_id)?;
        }
        let mut report = PromotionReport::default();
        let candidates: Vec<Candidate> = self
            .candidates_for_run(run_id)?
            .into_iter()
            .filter(|c| c.state == CandidateState::New)
            .collect();
        for candidate in candidates {
            let body = &candidate.body;
            let project = body.project_id.clone();
            let project = project.as_deref();
            let game = body.game_id.clone();
            let game = game.as_deref();
            let owner = game.or(project);

            // 1. The same canonical key: a repeat.
            if let Some(existing) =
                self.live_record_where("ckey", project, game, &candidate.ckey)?
            {
                self.merge_candidate_into(existing, &candidate)?;
                self.set_candidate_state(candidate.id, CandidateState::Merged)?;
                report.merged.push((candidate.id, existing));
                continue;
            }
            let qualifies = body.weight + 1e-9 >= PROMOTE_WEIGHT
                || candidate.distinct_steps() >= PROMOTE_STEPS
                || body.origin == Origin::UserCorrection
                || body.kind == RecordKind::Win
                || body.origin == Origin::Scan
                || self.recurred(owner, &candidate.ckey)?;

            // 2. The same slot: a single valued fact, settled once the outcome is known.
            let mut settled = None;
            if let Some(slot) = &body.slot {
                if !run_end {
                    continue;
                }
                if let Some(old) = self.live_record_where("slot", project, game, slot)? {
                    settled = Some(self.settle_slot(old, &candidate, verified, &mut report)?);
                }
            }

            // 3. Near neighbors: a near duplicate merges, opposite advice is settled,
            // related records are linked.
            let mut related = Vec::new();
            if settled.is_none() {
                let text = format!("{} {}", body.trigger, body.action);
                let neighbors = self.neighbors(project, game, &text)?;
                let negated = is_negated(&body.action);
                let opposite = neighbors
                    .iter()
                    .find(|n| n.similarity >= RELATED_JACCARD && is_negated(&n.action) != negated);
                let same = neighbors.iter().find(|n| {
                    n.similarity >= NEAR_DUPLICATE_JACCARD && is_negated(&n.action) == negated
                });
                if let Some(same) = same {
                    let id = same.id;
                    self.merge_candidate_into(id, &candidate)?;
                    self.set_candidate_state(candidate.id, CandidateState::Merged)?;
                    report.merged.push((candidate.id, id));
                    continue;
                }
                if let Some(opposite) = opposite
                    && qualifies
                {
                    let opposite = opposite.clone();
                    settled = Some(self.settle_opposite(&opposite, &candidate, &mut report)?);
                } else {
                    related = neighbors
                        .iter()
                        .filter(|n| n.similarity >= RELATED_JACCARD)
                        .map(|n| n.id)
                        .collect();
                }
            }

            // 4 and 5. A new candidate is promoted only when a rule holds.
            let placed = match settled {
                Some(Settled::Dropped) => {
                    self.set_candidate_state(candidate.id, CandidateState::Dropped)?;
                    report.dropped.push(candidate.id);
                    continue;
                }
                Some(Settled::Placed(placed)) => placed,
                None if qualifies => self.place(Self::proposed_from(&candidate))?,
                None => {
                    if run_end {
                        self.set_candidate_state(candidate.id, CandidateState::Dropped)?;
                        self.remember_dropped(owner, &candidate.ckey)?;
                        report.dropped.push(candidate.id);
                        report.weak.push(candidate.id);
                    }
                    continue;
                }
            };
            self.forget_dropped(owner, &candidate.ckey)?;
            match placed {
                Placed::Confirmed(id) => {
                    self.set_candidate_state(candidate.id, CandidateState::Merged)?;
                    report.merged.push((candidate.id, id));
                    continue;
                }
                Placed::New(id) => {
                    self.set_candidate_state(candidate.id, CandidateState::Promoted)?;
                    report.promoted.push((candidate.id, id));
                }
                Placed::Replaced { new, old } => {
                    self.set_candidate_state(candidate.id, CandidateState::Promoted)?;
                    report.promoted.push((candidate.id, new));
                    report.superseded.push(old);
                }
            }
            let id = placed.id();
            for other in related {
                self.add_link(id, other)?;
                report.related.push((id, other));
            }
            if body.kind == RecordKind::Win {
                self.link_win_to_failures(id, &mut report)?;
            }
        }
        Ok(report)
    }

    /// The run end candidate pass, kept under its phase 2 name for callers that do not
    /// know the run's outcome.
    pub fn promote_run_candidates(&mut self, run_id: &str) -> Result<PromotionReport, MemoryError> {
        self.curate_candidates(run_id, Pass::RunEnd { verified: false })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewCandidate, Topic};

    fn candidate(
        run: &str,
        kind: RecordKind,
        origin: Origin,
        action: &str,
        weight: f64,
    ) -> NewCandidate {
        NewCandidate {
            run_id: run.into(),
            project_id: Some("p".into()),
            game_id: None,
            target_hash: None,
            step: 2,
            origin,
            kind,
            topic: None,
            slot: None,
            trigger: "editing config.toml".into(),
            action: action.into(),
            why: None,
            paths: vec![],
            weight,
            evidence: vec![Evidence::Event(5)],
        }
    }

    #[test]
    fn strong_candidates_become_records_weak_ones_are_dropped_and_repeats_confirm() {
        let mut store = SqliteStore::in_memory().unwrap();
        store
            .stage_candidate(candidate(
                "r1",
                RecordKind::Mistake,
                Origin::SelfAdmission,
                "the key is max_steps",
                0.8,
            ))
            .unwrap();
        store
            .stage_candidate(candidate(
                "r1",
                RecordKind::Mistake,
                Origin::SelfAdmission,
                "maybe the port",
                0.5,
            ))
            .unwrap();
        let mut seen_twice = candidate(
            "r1",
            RecordKind::Lesson,
            Origin::Revert,
            "approach x did not work",
            0.6,
        );
        store.stage_candidate(seen_twice.clone()).unwrap();
        seen_twice.step = 4;
        seen_twice.evidence = vec![Evidence::Event(9)];
        store.stage_candidate(seen_twice).unwrap();

        let report = store.promote_run_candidates("r1").unwrap();
        assert_eq!(report.promoted.len(), 2, "{report:?}");
        assert_eq!(report.dropped.len(), 1);
        let mistake = store.get(report.promoted[0].1).unwrap();
        assert_eq!(mistake.body.kind, RecordKind::Mistake);
        assert_eq!(mistake.body.source, Source::Model);
        assert_eq!(mistake.body.note, "the key is max_steps");
        assert_eq!(mistake.distinct_runs, 1);

        // The same mistake in a later run confirms the record instead of adding one.
        store
            .stage_candidate(candidate(
                "r2",
                RecordKind::Mistake,
                Origin::SelfAdmission,
                "the key is max_steps",
                0.8,
            ))
            .unwrap();
        let again = store.promote_run_candidates("r2").unwrap();
        assert_eq!(again.merged.len(), 1);
        let confirmed = store.get(again.merged[0].1).unwrap();
        assert_eq!(confirmed.confirmations, 1);
        assert_eq!(confirmed.distinct_runs, 2);
    }

    #[test]
    fn a_new_command_from_a_verified_run_supersedes_the_old_one() {
        let mut store = SqliteStore::in_memory().unwrap();
        let fact = |run: &str, cmd: &str| {
            let mut c = candidate(run, RecordKind::Fact, Origin::CommandFound, cmd, 0.7);
            c.slot = Some("cmd.test".into());
            c.topic = Some(Topic::Command);
            c.trigger = "cmd.test".into();
            c
        };
        store.stage_candidate(fact("r1", "cargo test")).unwrap();
        let first = store.promote_run_candidates("r1").unwrap().promoted[0].1;
        store
            .stage_candidate(fact("r2", "cargo test --workspace"))
            .unwrap();
        let report = store
            .curate_candidates("r2", Pass::RunEnd { verified: true })
            .unwrap();
        assert_eq!(report.superseded, vec![first]);
        assert_eq!(
            store.get(first).unwrap().status,
            crate::RecordStatus::Superseded
        );
    }
}
