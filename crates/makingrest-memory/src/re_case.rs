//! Investigation cases: what is being worked out about a binary, and how far it got.
//!
//! A case belongs to one target hash and holds hypotheses, candidates, the evidence for and
//! against each, the stages completed, and the exact next action. It lives in the same
//! database as the findings, so another run, or another process, can go on with it.
//!
//! The items of a case are one JSON document with a revision. A change names the revision
//! it was made against, and the read, the check, and the write share one immediate
//! transaction, so a writer with an old view is turned away and never overwrites. Nothing
//! removes an item or a link: what was eliminated, and evidence on both sides, stays.

use crate::re_evidence::{RE_VALUE_CHARS, clip, immediate, touch_target};
use crate::re_job::ReJob;
use crate::sqlite::backend;
use crate::{MemoryError, SqliteStore};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::fmt;

pub(crate) const CASE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS re_cases (
  case_id TEXT PRIMARY KEY,
  target_hash TEXT NOT NULL,
  title TEXT NOT NULL,
  revision INTEGER NOT NULL,
  document TEXT NOT NULL,
  run_id TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS re_cases_target ON re_cases(target_hash, updated_at);
CREATE TABLE IF NOT EXISTS re_case_runs (
  seq INTEGER PRIMARY KEY,
  case_id TEXT NOT NULL,
  run_id TEXT NOT NULL,
  UNIQUE (case_id, run_id)
);
";

/// Most hypotheses, most candidates, and most completed stages of one case.
pub const RE_CASE_ITEMS: usize = 64;
/// Most evidence links of one item, both stances together.
pub const RE_CASE_LINKS: usize = 32;
/// Most changes in one update.
pub const RE_CASE_CHANGES: usize = 32;
const TITLE_CHARS: usize = 200;
const ID_CHARS: usize = 64;
const STAGE_CHARS: usize = 80;
const NEXT_ACTION_CHARS: usize = 1000;
/// What a checkpoint shows of a title, of an item's text, and of the completed stages. The
/// next action, ids, and statuses are never cut.
const SHOWN_TITLE: usize = 60;
const SHOWN_TEXT: usize = 120;
const SHOWN_STAGES: usize = 240;
/// Evidence ids a checkpoint names for each side of an item, the latest linked.
const SHOWN_LINKS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReCaseStatus {
    Open,
    /// Hypotheses only.
    Supported,
    /// Hypotheses only.
    Refuted,
    /// Candidates only.
    Confirmed,
    /// Candidates only.
    Eliminated,
}

text_enum!(ReCaseStatus {
    Open => "open",
    Supported => "supported",
    Refuted => "refuted",
    Confirmed => "confirmed",
    Eliminated => "eliminated",
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReCaseStance {
    Support,
    Refute,
}

text_enum!(ReCaseStance {
    Support => "support",
    Refute => "refute",
});

/// A hypothesis or a candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReCaseItem {
    pub id: String,
    pub text: String,
    pub status: ReCaseStatus,
    /// Evidence for it, in the order it was linked. The same evidence may also refute it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supports: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refutes: Vec<String>,
}

/// The part of a case that changes, as stored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReCaseDocument {
    pub hypotheses: Vec<ReCaseItem>,
    pub candidates: Vec<ReCaseItem>,
    /// In the order they were completed.
    pub completed_stages: Vec<String>,
    pub next_action: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReCase {
    pub case_id: String,
    pub target_hash: String,
    pub title: String,
    /// 1 when created, and one more after each update that changed something.
    pub revision: u64,
    pub document: ReCaseDocument,
    /// The run that wrote it last.
    pub run_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// What a digest shows of a case, so the investigation goes on after a reset.
pub(crate) struct CaseCheckpoint {
    /// The id, revision, and totals.
    pub head: String,
    /// The exact next action.
    pub next: String,
    /// Stands in for both where the next action has no room.
    pub short: String,
    /// The completed stages, then the items, most important first.
    pub details: Vec<String>,
}

fn flat(text: &str, max: usize) -> String {
    clip(&text.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// Text on one line without changing it: as it is, or as a JSON string where line breaks
/// or spaces at its ends would be lost.
fn exact(text: &str) -> String {
    if text.trim() == text && !text.contains(char::is_control) {
        format!("next_action: {text}")
    } else {
        format!("next_action (JSON string): {}", serde_json::json!(text))
    }
}

/// `3 candidates (2 eliminated, 1 open)`.
fn tally(what: &str, items: &[ReCaseItem]) -> String {
    use ReCaseStatus::*;
    let counts: Vec<String> = [Refuted, Eliminated, Open, Supported, Confirmed]
        .iter()
        .filter_map(|status| {
            let count = items.iter().filter(|i| i.status == *status).count();
            (count > 0).then(|| format!("{count} {status}"))
        })
        .collect();
    if counts.is_empty() {
        return format!("0 {what}");
    }
    format!("{} {what} ({})", items.len(), counts.join(", "))
}

impl ReCaseItem {
    /// `eliminated candidate c1: 0x1010 [refuted by ev_b; supported by ev_a]`.
    fn line(&self, kind: &str) -> String {
        let side = |what: &str, ids: &[String]| {
            let earlier = ids.len().saturating_sub(SHOWN_LINKS);
            let mut text = format!("{what} by {}", ids[earlier..].join(", "));
            if earlier > 0 {
                text.push_str(&format!(" and {earlier} earlier"));
            }
            (!ids.is_empty()).then_some(text)
        };
        let links: Vec<String> = [
            side("refuted", &self.refutes),
            side("supported", &self.supports),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut line = format!(
            "{} {kind} {}: {}",
            self.status,
            self.id,
            flat(&self.text, SHOWN_TEXT)
        );
        if !links.is_empty() {
            line.push_str(&format!(" [{}]", links.join("; ")));
        }
        line
    }
}

impl ReCase {
    /// `others` is how many more cases the target has, and `job` the one left unfinished.
    pub(crate) fn checkpoint(
        &self,
        target: &str,
        others: usize,
        job: Option<&ReJob>,
    ) -> CaseCheckpoint {
        let document = &self.document;
        let id = format!("case {} revision {}", self.case_id, self.revision);
        let job = job.map_or(String::new(), |job| format!(", {}", job.line()));
        let next = document.next_action.as_deref();
        let mut head = format!(
            "{id} on {target} ({}): {}, {}, {} stages completed",
            flat(&self.title, SHOWN_TITLE),
            tally("hypotheses", &document.hypotheses),
            tally("candidates", &document.candidates),
            document.completed_stages.len(),
        );
        if others > 0 {
            head.push_str(&format!(", {others} other cases on this binary"));
        }
        head.push_str(&job);
        let short = match next {
            Some(text) => format!(
                "{id}{job}; its next_action ({} characters) did not fit: re_analysis_case show",
                text.chars().count()
            ),
            None => format!("{id}{job}; next_action: not set"),
        };

        let mut details = Vec::new();
        if let Some(stages) = stages_line(&document.completed_stages) {
            details.push(stages);
        }
        let of = |wanted: [ReCaseStatus; 2]| {
            let hypotheses = document.hypotheses.iter().map(|i| (i, "hypothesis"));
            let candidates = document.candidates.iter().map(|i| (i, "candidate"));
            hypotheses
                .chain(candidates)
                .filter(move |(item, _)| wanted.contains(&item.status))
                .map(|(item, kind)| item.line(kind))
        };
        // Turn about, so many of one kind do not hide the other.
        let mut ruled_out = of([ReCaseStatus::Refuted, ReCaseStatus::Eliminated]);
        let mut open = of([ReCaseStatus::Open, ReCaseStatus::Open]);
        loop {
            let pair = [ruled_out.next(), open.next()];
            if pair.iter().all(Option::is_none) {
                break;
            }
            details.extend(pair.into_iter().flatten());
        }
        details.extend(of([ReCaseStatus::Supported, ReCaseStatus::Confirmed]));
        CaseCheckpoint {
            head,
            next: next.map_or("next_action: not set".into(), exact),
            short,
            details,
        }
    }
}

/// The completed stages in order, the latest ones when there are too many to show.
fn stages_line(stages: &[String]) -> Option<String> {
    let mut shown: Vec<String> = Vec::new();
    let mut chars = 0;
    for stage in stages.iter().rev() {
        let stage = flat(stage, STAGE_CHARS);
        chars += stage.chars().count() + 2;
        if chars > SHOWN_STAGES {
            break;
        }
        shown.push(stage);
    }
    shown.reverse();
    let earlier = stages.len() - shown.len();
    let note = if earlier > 0 {
        format!("{earlier} earlier, then ")
    } else {
        String::new()
    };
    (!stages.is_empty()).then(|| format!("completed stages: {note}{}", shown.join("; ")))
}

/// One change to a case. Saying again what already stands changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReCaseChange<'a> {
    AddHypothesis {
        id: &'a str,
        text: &'a str,
    },
    AddCandidate {
        id: &'a str,
        text: &'a str,
    },
    SetStatus {
        id: &'a str,
        status: ReCaseStatus,
    },
    /// `evidence` is an `rs_...` handle or an evidence id of the case's target.
    LinkEvidence {
        id: &'a str,
        evidence: &'a str,
        stance: ReCaseStance,
    },
    CompleteStage(&'a str),
    /// Kept exactly as given; `None` clears it.
    SetNextAction(Option<&'a str>),
}

#[derive(Debug)]
pub enum ReCaseError {
    /// An argument is malformed or over a limit.
    Invalid(String),
    UnknownCase(String),
    UnknownItem {
        case_id: String,
        id: String,
    },
    /// No such evidence is stored for the case's target.
    UnknownEvidence(String),
    Stale {
        case_id: String,
        expected: u64,
        current: u64,
    },
    Store(MemoryError),
}

impl fmt::Display for ReCaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(why) => write!(f, "malformed case request: {why}"),
            Self::UnknownCase(id) => write!(f, "unknown case `{id}`"),
            Self::UnknownItem { case_id, id } => {
                write!(
                    f,
                    "unknown case item `{id}`: {case_id} has no such hypothesis or candidate"
                )
            }
            Self::UnknownEvidence(why) => write!(f, "unknown case evidence {why}"),
            Self::Stale {
                case_id,
                expected,
                current,
            } => write!(
                f,
                "stale case revision: {case_id} is at revision {current}, not {expected}; nothing was changed"
            ),
            Self::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ReCaseError {}

impl From<MemoryError> for ReCaseError {
    fn from(e: MemoryError) -> Self {
        Self::Store(e)
    }
}

fn store_error(e: rusqlite::Error) -> ReCaseError {
    ReCaseError::Store(backend(e))
}

/// The start of an argument, short enough to repeat in an error.
fn quoted(text: &str) -> String {
    text.chars().take(ID_CHARS).collect()
}

/// Text is refused when it is too long, never cut: a cut claim or command misleads.
fn bounded(what: &str, text: &str, max: usize) -> Result<(), ReCaseError> {
    if text.trim().is_empty() {
        return Err(ReCaseError::Invalid(format!("{what} is empty")));
    }
    let chars = text.chars().count();
    if chars > max {
        return Err(ReCaseError::Invalid(format!(
            "{what} has {chars} characters, and at most {max} are kept"
        )));
    }
    Ok(())
}

fn check_id(id: &str) -> Result<(), ReCaseError> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    if id.is_empty() || id.len() > ID_CHARS || !id.chars().all(plain) {
        return Err(ReCaseError::Invalid(format!(
            "item id `{}` is not 1 to {ID_CHARS} letters, digits, `_`, `-`, or `.`",
            quoted(id)
        )));
    }
    Ok(())
}

fn check_room(what: &str, held: usize) -> Result<(), ReCaseError> {
    if held >= RE_CASE_ITEMS {
        return Err(ReCaseError::Invalid(format!(
            "a case holds at most {RE_CASE_ITEMS} {what}"
        )));
    }
    Ok(())
}

impl ReCaseDocument {
    fn new_item(&self, id: &str, text: &str) -> Result<ReCaseItem, ReCaseError> {
        check_id(id)?;
        bounded("item text", text, RE_VALUE_CHARS)?;
        // One namespace, so an id alone names an item.
        if self
            .hypotheses
            .iter()
            .chain(&self.candidates)
            .any(|i| i.id == id)
        {
            return Err(ReCaseError::Invalid(format!(
                "item id `{id}` is already used in this case"
            )));
        }
        Ok(ReCaseItem {
            id: id.to_string(),
            text: text.trim().to_string(),
            status: ReCaseStatus::Open,
            supports: Vec::new(),
            refutes: Vec::new(),
        })
    }

    /// The item with an id, and whether it is a hypothesis.
    fn item(&mut self, case_id: &str, id: &str) -> Result<(&mut ReCaseItem, bool), ReCaseError> {
        let hypotheses = self.hypotheses.iter_mut().map(|item| (item, true));
        let candidates = self.candidates.iter_mut().map(|item| (item, false));
        hypotheses
            .chain(candidates)
            .find(|(item, _)| item.id == id)
            .ok_or_else(|| ReCaseError::UnknownItem {
                case_id: case_id.to_string(),
                id: quoted(id),
            })
    }

    fn apply(
        &mut self,
        conn: &Connection,
        case_id: &str,
        target_hash: &str,
        change: &ReCaseChange<'_>,
    ) -> Result<(), ReCaseError> {
        match *change {
            ReCaseChange::AddHypothesis { id, text } => {
                check_room("hypotheses", self.hypotheses.len())?;
                let item = self.new_item(id, text)?;
                self.hypotheses.push(item);
            }
            ReCaseChange::AddCandidate { id, text } => {
                check_room("candidates", self.candidates.len())?;
                let item = self.new_item(id, text)?;
                self.candidates.push(item);
            }
            ReCaseChange::SetStatus { id, status } => {
                use ReCaseStatus::*;
                let (item, hypothesis) = self.item(case_id, id)?;
                let (kind, allowed) = if hypothesis {
                    ("hypothesis", [Open, Supported, Refuted])
                } else {
                    ("candidate", [Open, Confirmed, Eliminated])
                };
                if !allowed.contains(&status) {
                    return Err(ReCaseError::Invalid(format!(
                        "`{id}` is a {kind}, whose status is {}, {}, or {}, not {status}",
                        allowed[0], allowed[1], allowed[2]
                    )));
                }
                item.status = status;
            }
            ReCaseChange::LinkEvidence {
                id,
                evidence,
                stance,
            } => {
                let (item, _) = self.item(case_id, id)?;
                check_evidence(conn, target_hash, evidence)?;
                let held = item.supports.len() + item.refutes.len();
                let side = match stance {
                    ReCaseStance::Support => &mut item.supports,
                    ReCaseStance::Refute => &mut item.refutes,
                };
                if side.iter().any(|known| known == evidence) {
                    return Ok(());
                }
                if held >= RE_CASE_LINKS {
                    return Err(ReCaseError::Invalid(format!(
                        "`{id}` already has {RE_CASE_LINKS} evidence links, the most one item holds"
                    )));
                }
                side.push(evidence.to_string());
            }
            ReCaseChange::CompleteStage(stage) => {
                bounded("stage", stage, STAGE_CHARS)?;
                let stage = stage.trim();
                if self.completed_stages.iter().any(|done| done == stage) {
                    return Ok(());
                }
                check_room("completed stages", self.completed_stages.len())?;
                self.completed_stages.push(stage.to_string());
            }
            ReCaseChange::SetNextAction(action) => {
                if let Some(action) = action {
                    bounded("next_action", action, NEXT_ACTION_CHARS)?;
                }
                self.next_action = action.map(str::to_string);
            }
        }
        Ok(())
    }
}

/// Evidence must be stored, and not be about another binary. A saved result with no target
/// of its own, such as a query over others, is taken.
fn check_evidence(conn: &Connection, target_hash: &str, evidence: &str) -> Result<(), ReCaseError> {
    let owner: Option<Option<String>> = if evidence.starts_with("rs_") {
        conn.query_row(
            "SELECT target_hash FROM re_spills WHERE handle = ?1",
            params![evidence],
            |row| row.get(0),
        )
    } else {
        // Two binaries may have the same evidence id; the case's own comes first.
        conn.query_row(
            "SELECT target_hash FROM re_evidence WHERE evidence_id = ?1
             ORDER BY target_hash = ?2 DESC LIMIT 1",
            params![evidence, target_hash],
            |row| row.get(0),
        )
    }
    .optional()
    .map_err(store_error)?;
    let name = quoted(evidence);
    match owner {
        None => Err(ReCaseError::UnknownEvidence(format!(
            "`{name}`: nothing is stored under it"
        ))),
        Some(Some(owner)) if owner != target_hash => Err(ReCaseError::UnknownEvidence(format!(
            "`{name}`: it is about another binary than the case"
        ))),
        Some(_) => Ok(()),
    }
}

/// Records that a run worked on a case; the latest has the highest `seq`.
fn touch_case(conn: &Connection, case: &ReCase, run_id: &str, now: i64) -> Result<(), ReCaseError> {
    touch_target(conn, &case.target_hash, run_id, now)?;
    conn.execute(
        "INSERT OR REPLACE INTO re_case_runs (case_id, run_id) VALUES (?1, ?2)",
        params![case.case_id, run_id],
    )
    .map_err(store_error)?;
    Ok(())
}

const CASE_COLUMNS: &str =
    "case_id, target_hash, title, revision, document, run_id, created_at, updated_at";

fn case_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ReCase> {
    let document: String = row.get(4)?;
    let document = serde_json::from_str(&document).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(ReCase {
        case_id: row.get(0)?,
        target_hash: row.get(1)?,
        title: row.get(2)?,
        revision: row.get::<_, i64>(3)? as u64,
        document,
        run_id: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

fn find_case(conn: &Connection, case_id: &str) -> Result<ReCase, ReCaseError> {
    conn.query_row(
        &format!("SELECT {CASE_COLUMNS} FROM re_cases WHERE case_id = ?1"),
        params![case_id],
        case_from_row,
    )
    .optional()
    .map_err(store_error)?
    .ok_or_else(|| ReCaseError::UnknownCase(quoted(case_id)))
}

fn document_text(document: &ReCaseDocument) -> Result<String, ReCaseError> {
    serde_json::to_string(document)
        .map_err(|e| ReCaseError::Store(MemoryError::Backend(e.to_string())))
}

impl SqliteStore {
    /// Opens a case on a target. Each call makes a new one.
    pub fn re_create_case(
        &self,
        target_hash: &str,
        title: &str,
        run_id: Option<&str>,
    ) -> Result<ReCase, ReCaseError> {
        bounded("title", title, TITLE_CHARS)?;
        let now = self.clock.now_ms();
        let document = document_text(&ReCaseDocument::default())?;
        let tx = immediate(&self.conn)?;
        let case = tx
            .query_row(
                &format!(
                    "INSERT INTO re_cases ({CASE_COLUMNS})
                     VALUES ('case_' || lower(hex(randomblob(8))), ?1, ?2, 1, ?3, ?4, ?5, ?5)
                     RETURNING {CASE_COLUMNS}"
                ),
                params![target_hash, title.trim(), document, run_id, now],
                case_from_row,
            )
            .map_err(store_error)?;
        if let Some(run) = run_id {
            touch_case(&tx, &case, run, now)?;
        }
        tx.commit().map_err(store_error)?;
        Ok(case)
    }

    /// Records that a run took a case up, so its digests show that one.
    pub fn re_take_up_case(&self, case_id: &str, run_id: &str) -> Result<(), ReCaseError> {
        let tx = immediate(&self.conn)?;
        let case = find_case(&tx, case_id)?;
        touch_case(&tx, &case, run_id, self.clock.now_ms())?;
        tx.commit().map_err(store_error)
    }

    /// The case to go on with for a target, and how many others it has: the one the run
    /// worked on last, or else the one changed last.
    pub fn re_active_case(
        &self,
        target_hash: &str,
        run_id: Option<&str>,
    ) -> Result<Option<(ReCase, usize)>, MemoryError> {
        let case = self
            .conn
            .query_row(
                &format!(
                    "SELECT {CASE_COLUMNS} FROM re_cases WHERE target_hash = ?1
                     ORDER BY (SELECT seq FROM re_case_runs r
                               WHERE r.case_id = re_cases.case_id AND r.run_id = ?2)
                                DESC NULLS LAST,
                              updated_at DESC, rowid DESC LIMIT 1"
                ),
                params![target_hash, run_id],
                case_from_row,
            )
            .optional()
            .map_err(backend)?;
        let Some(case) = case else {
            return Ok(None);
        };
        let held: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM re_cases WHERE target_hash = ?1",
                params![target_hash],
                |row| row.get(0),
            )
            .map_err(backend)?;
        Ok(Some((case, (held as usize).saturating_sub(1))))
    }

    pub fn re_case(&self, case_id: &str) -> Result<ReCase, ReCaseError> {
        find_case(&self.conn, case_id)
    }

    /// The cases of a target, last changed first.
    pub fn re_cases_for(
        &self,
        target_hash: &str,
        limit: usize,
    ) -> Result<Vec<ReCase>, ReCaseError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {CASE_COLUMNS} FROM re_cases WHERE target_hash = ?1
                 ORDER BY updated_at DESC, rowid DESC LIMIT ?2"
            ))
            .map_err(store_error)?;
        let rows = stmt
            .query_map(params![target_hash, limit as i64], case_from_row)
            .map_err(store_error)?;
        rows.collect::<Result<_, _>>().map_err(store_error)
    }

    /// Makes all of `changes` in order, or none of them, and returns the case as it then
    /// is. Fails when the case is no longer at `expected_revision`. Changes that leave the
    /// case as it was keep its revision.
    pub fn re_update_case(
        &self,
        case_id: &str,
        expected_revision: u64,
        changes: &[ReCaseChange<'_>],
        run_id: Option<&str>,
    ) -> Result<ReCase, ReCaseError> {
        if changes.is_empty() || changes.len() > RE_CASE_CHANGES {
            return Err(ReCaseError::Invalid(format!(
                "an update takes 1 to {RE_CASE_CHANGES} changes, not {}",
                changes.len()
            )));
        }
        let now = self.clock.now_ms();
        // Taken before the read, so no other writer gets between it and the write.
        let tx = immediate(&self.conn)?;
        let mut case = find_case(&tx, case_id)?;
        if case.revision != expected_revision {
            return Err(ReCaseError::Stale {
                case_id: case.case_id,
                expected: expected_revision,
                current: case.revision,
            });
        }
        let before = case.document.clone();
        for change in changes {
            case.document
                .apply(&tx, &case.case_id, &case.target_hash, change)?;
        }
        if case.document == before {
            return Ok(case);
        }
        case.revision += 1;
        case.updated_at = now;
        if let Some(run) = run_id {
            case.run_id = Some(run.to_string());
            touch_case(&tx, &case, run, now)?;
        }
        tx.execute(
            "UPDATE re_cases SET revision = ?2, document = ?3, run_id = ?4, updated_at = ?5
             WHERE case_id = ?1",
            params![
                case.case_id,
                case.revision as i64,
                document_text(&case.document)?,
                case.run_id,
                now
            ],
        )
        .map_err(store_error)?;
        tx.commit().map_err(store_error)?;
        Ok(case)
    }
}
