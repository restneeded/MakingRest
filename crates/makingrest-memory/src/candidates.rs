//! Candidates, from docs/memory-v2.md (data model and capture).
//!
//! Candidates are not memory. They are the staging area for one run: capture writes
//! them cheaply as signals appear, curation turns the good ones into records, and they
//! are removed in bulk afterwards. Every text is redacted before it is stored.

use crate::ckey::canonical_key;
use crate::redact::redact;
use crate::sqlite::{backend, bad, decode_evidence_list, encode_evidence_list};
use crate::{Evidence, MemoryError, Origin, RecordKind, SqliteStore, Topic};
use rusqlite::params;

/// Most candidates one run may stage. Later ones are dropped. From docs/memory-v2.md.
pub const CANDIDATES_PER_RUN: usize = 40;
/// Weight a repeat of a staged candidate adds. A starting value, to tune in phase 7.
pub const CANDIDATE_REPEAT_BONUS: f64 = 0.1;

/// What became of a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CandidateState {
    New,
    /// Folded into an existing record.
    Merged,
    /// Became a record of its own.
    Promoted,
    Dropped,
}

impl CandidateState {
    pub fn as_str(self) -> &'static str {
        match self {
            CandidateState::New => "new",
            CandidateState::Merged => "merged",
            CandidateState::Promoted => "promoted",
            CandidateState::Dropped => "dropped",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "new" => Some(CandidateState::New),
            "merged" => Some(CandidateState::Merged),
            "promoted" => Some(CandidateState::Promoted),
            "dropped" => Some(CandidateState::Dropped),
            _ => None,
        }
    }
}

/// A candidate as capture writes it.
#[derive(Debug, Clone, PartialEq)]
pub struct NewCandidate {
    pub run_id: String,
    /// None for a candidate meant to be global.
    pub project_id: Option<String>,
    /// The game scope, when the candidate belongs to a game.
    pub game_id: Option<String>,
    /// The binary hash the candidate was learned against.
    pub target_hash: Option<String>,
    pub step: u32,
    pub origin: Origin,
    pub kind: RecordKind,
    pub topic: Option<Topic>,
    pub slot: Option<String>,
    /// When this applies.
    pub trigger: String,
    /// What to do or avoid.
    pub action: String,
    pub why: Option<String>,
    pub paths: Vec<String>,
    /// How strongly the signal suggests this is worth keeping, 0.0 to 1.0.
    pub weight: f64,
    pub evidence: Vec<Evidence>,
}

/// A stored candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub id: i64,
    pub body: NewCandidate,
    pub ckey: String,
    pub state: CandidateState,
    pub created_at: i64,
}

impl Candidate {
    /// How many distinct steps saw this candidate: one event of evidence per step.
    pub fn distinct_steps(&self) -> usize {
        let mut seen: Vec<u64> = self
            .body
            .evidence
            .iter()
            .filter_map(|e| match e {
                Evidence::Event(seq) => Some(*seq),
                _ => None,
            })
            .collect();
        seen.sort_unstable();
        seen.dedup();
        seen.len().max(1)
    }
}

impl SqliteStore {
    /// Stages a candidate for this run, redacting its text first. A candidate with the
    /// same canonical key as one already staged in this run is merged into it. Returns
    /// the id, or None when the run already has `CANDIDATES_PER_RUN` candidates.
    pub fn stage_candidate(&mut self, candidate: NewCandidate) -> Result<Option<i64>, MemoryError> {
        let trigger = redact(&candidate.trigger).as_str().to_string();
        let action = redact(&candidate.action).as_str().to_string();
        let why = candidate
            .why
            .as_deref()
            .map(|w| redact(w).as_str().to_string());
        let ckey = canonical_key(&trigger, &action);
        // A note a person deleted or purged is not captured again.
        let scope_id = candidate
            .game_id
            .as_deref()
            .or(candidate.project_id.as_deref());
        if self.is_tombstoned(scope_id, &ckey)? {
            return Ok(None);
        }
        // A repeat within the run adds evidence and weight instead of a row (tier 0).
        if let Some(existing) = self.new_candidate_with_key(&candidate.run_id, &ckey)? {
            let mut evidence = existing.body.evidence.clone();
            if existing.body.step != candidate.step {
                for item in &candidate.evidence {
                    if !evidence.contains(item) {
                        evidence.push(item.clone());
                    }
                }
            }
            let weight =
                (existing.body.weight.max(candidate.weight) + CANDIDATE_REPEAT_BONUS).min(1.0);
            self.conn
                .execute(
                    "UPDATE candidates SET weight = ?1, evidence = ?2 WHERE id = ?3",
                    params![weight, encode_evidence_list(&evidence), existing.id],
                )
                .map_err(backend)?;
            return Ok(Some(existing.id));
        }
        let staged: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM candidates WHERE run_id = ?1",
                params![candidate.run_id],
                |row| row.get(0),
            )
            .map_err(backend)?;
        if staged.max(0) as usize >= CANDIDATES_PER_RUN {
            return Ok(None);
        }
        self.conn
            .execute(
                "INSERT INTO candidates (run_id, project_id, game_id, target_hash, step, origin, kind, topic, slot, trigger, action, why, paths, ckey, weight, evidence, state, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, 'new', ?17)",
                params![
                    candidate.run_id,
                    candidate.project_id,
                    candidate.game_id,
                    candidate.target_hash,
                    i64::from(candidate.step),
                    candidate.origin.as_str(),
                    candidate.kind.as_str(),
                    candidate.topic.map(Topic::as_str),
                    candidate.slot,
                    trigger,
                    action,
                    why,
                    candidate.paths.join(","),
                    ckey,
                    candidate.weight.clamp(0.0, 1.0),
                    encode_evidence_list(&candidate.evidence),
                    self.clock.now_ms(),
                ],
            )
            .map_err(backend)?;
        Ok(Some(self.conn.last_insert_rowid()))
    }

    /// The candidates of a run, in the order they were staged.
    pub fn candidates_for_run(&self, run_id: &str) -> Result<Vec<Candidate>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, run_id, project_id, game_id, target_hash, step, origin, kind, topic, slot, trigger, action, why, paths, ckey, weight, evidence, state, created_at FROM candidates WHERE run_id = ?1 ORDER BY id")
            .map_err(backend)?;
        type Row = (
            i64,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            String,
            Option<String>,
            String,
            String,
            f64,
            String,
            String,
            i64,
        );
        let rows = stmt
            .query_map(params![run_id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                    r.get(15)?,
                    r.get(16)?,
                    r.get(17)?,
                    r.get(18)?,
                ))
            })
            .map_err(backend)?;
        let mut out = Vec::new();
        for row in rows {
            let row: Row = row.map_err(backend)?;
            let topic = match row.8.as_deref() {
                Some(t) => Some(Topic::parse(t).ok_or_else(|| bad("topic", t))?),
                None => None,
            };
            out.push(Candidate {
                id: row.0,
                body: NewCandidate {
                    run_id: row.1,
                    project_id: row.2,
                    game_id: row.3,
                    target_hash: row.4,
                    step: row.5.max(0) as u32,
                    origin: Origin::parse(&row.6).ok_or_else(|| bad("origin", &row.6))?,
                    kind: RecordKind::parse(&row.7).ok_or_else(|| bad("kind", &row.7))?,
                    topic,
                    slot: row.9,
                    trigger: row.10,
                    action: row.11,
                    why: row.12,
                    paths: row
                        .13
                        .split(',')
                        .filter(|p| !p.is_empty())
                        .map(str::to_string)
                        .collect(),
                    weight: row.15,
                    evidence: decode_evidence_list(&row.16),
                },
                ckey: row.14,
                state: CandidateState::parse(&row.17).ok_or_else(|| bad("state", &row.17))?,
                created_at: row.18,
            });
        }
        Ok(out)
    }

    fn new_candidate_with_key(
        &self,
        run_id: &str,
        ckey: &str,
    ) -> Result<Option<Candidate>, MemoryError> {
        Ok(self
            .candidates_for_run(run_id)?
            .into_iter()
            .find(|c| c.ckey == ckey && c.state == CandidateState::New))
    }

    /// Runs that still have candidates, oldest first. A run that ended normally has
    /// none left, so these are runs that crashed or were killed before curation.
    pub fn candidate_runs(&self) -> Result<Vec<String>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare("SELECT run_id FROM candidates GROUP BY run_id ORDER BY MIN(id)")
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![], |row| row.get::<_, String>(0))
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    /// Raises a staged candidate's weight, for example when a revert corroborates a self
    /// admission a few steps later. Capped at 1.0.
    pub fn raise_candidate(&mut self, id: i64, by: f64) -> Result<(), MemoryError> {
        self.conn
            .execute(
                "UPDATE candidates SET weight = MIN(1.0, weight + ?1) WHERE id = ?2",
                params![by, id],
            )
            .map_err(backend)?;
        Ok(())
    }

    /// Sets what became of a candidate.
    pub fn set_candidate_state(
        &mut self,
        id: i64,
        state: CandidateState,
    ) -> Result<(), MemoryError> {
        let changed = self
            .conn
            .execute(
                "UPDATE candidates SET state = ?1 WHERE id = ?2",
                params![state.as_str(), id],
            )
            .map_err(backend)?;
        if changed == 0 {
            return Err(MemoryError::Backend(format!("no candidate {id}")));
        }
        Ok(())
    }

    /// Removes every candidate of a run, after curation. Returns how many went.
    pub fn remove_candidates(&mut self, run_id: &str) -> Result<usize, MemoryError> {
        self.conn
            .execute("DELETE FROM candidates WHERE run_id = ?1", params![run_id])
            .map_err(backend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ManualClock;
    use std::sync::Arc;

    fn candidate(run: &str, action: &str) -> NewCandidate {
        NewCandidate {
            run_id: run.into(),
            project_id: Some("p1".into()),
            game_id: None,
            target_hash: None,
            step: 3,
            origin: Origin::SelfAdmission,
            kind: RecordKind::Mistake,
            topic: Some(Topic::Gotcha),
            slot: None,
            trigger: "editing the config".into(),
            action: action.into(),
            why: Some("the key was renamed".into()),
            paths: vec!["crates/x/**".into()],
            weight: 0.8,
            evidence: vec![Evidence::Run(run.into())],
        }
    }

    #[test]
    fn candidates_round_trip_redacted_and_capped_per_run() {
        let clock = ManualClock::new(1_000);
        let mut store = SqliteStore::in_memory()
            .unwrap()
            .with_clock(Arc::new(clock));
        let id = store
            .stage_candidate(candidate(
                "r1",
                "use max_steps with key sk-ant-abcdefghijklmnopqrstuvwxyz0123",
            ))
            .unwrap()
            .unwrap();
        let got = store.candidates_for_run("r1").unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, id);
        assert!(
            !got[0].body.action.contains("abcdefghijklmnopqrstuvwxyz"),
            "{}",
            got[0].body.action
        );
        assert_eq!(got[0].body.paths, vec!["crates/x/**"]);
        assert_eq!(got[0].body.kind, RecordKind::Mistake);
        assert_eq!(got[0].state, CandidateState::New);
        assert_eq!(got[0].created_at, 1_000);
        assert_eq!(got[0].ckey.len(), 16);

        for i in 1..CANDIDATES_PER_RUN {
            assert!(
                store
                    .stage_candidate(candidate("r1", &format!("note w{i}x")))
                    .unwrap()
                    .is_some()
            );
        }
        assert_eq!(
            store
                .stage_candidate(candidate("r1", "one too many"))
                .unwrap(),
            None
        );
        assert!(
            store
                .stage_candidate(candidate("r2", "another run"))
                .unwrap()
                .is_some()
        );

        store
            .set_candidate_state(id, CandidateState::Promoted)
            .unwrap();
        assert_eq!(
            store.candidates_for_run("r1").unwrap()[0].state,
            CandidateState::Promoted
        );
        assert_eq!(store.remove_candidates("r1").unwrap(), CANDIDATES_PER_RUN);
        assert!(store.candidates_for_run("r1").unwrap().is_empty());
        assert_eq!(store.candidates_for_run("r2").unwrap().len(), 1);
    }
}
