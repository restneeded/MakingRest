//! Reverse engineering evidence, kept by target binary hash.
//!
//! What a run learns about a binary (REA evidence ids, confirmed symbols, struct
//! layouts, offsets, short findings) and the crashes it diagnoses outlive the
//! conversation: they survive compaction, are shared by a planner and its parallel
//! executors through the same database file, and greet the next run that probes the same
//! binary. Facts are deduplicated by target, kind, and normalized key; a confirmed fact
//! is never overwritten by a weaker claim. Crashes are deduplicated by signature
//! (faulting module, RVA, and exception code), so a crash seen again is counted, not
//! filed twice.
//!
//! The tables are created with `IF NOT EXISTS` and do not change the schema version.

use crate::sqlite::backend;
use crate::{MemoryError, SqliteStore};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use std::fmt;

pub(crate) const RE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS re_targets (
  hash TEXT PRIMARY KEY,
  path TEXT NOT NULL,
  kind TEXT NOT NULL,
  arch TEXT,
  size INTEGER NOT NULL DEFAULT 0,
  first_seen INTEGER NOT NULL,
  last_seen INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS re_target_runs (
  target_hash TEXT NOT NULL,
  run_id TEXT NOT NULL,
  at INTEGER NOT NULL,
  PRIMARY KEY (target_hash, run_id)
);
CREATE TABLE IF NOT EXISTS re_evidence (
  id INTEGER PRIMARY KEY,
  target_hash TEXT NOT NULL,
  evidence_id TEXT NOT NULL,
  tool TEXT NOT NULL,
  summary TEXT NOT NULL,
  handle TEXT,
  run_id TEXT,
  created_at INTEGER NOT NULL,
  UNIQUE (target_hash, evidence_id)
);
CREATE INDEX IF NOT EXISTS re_evidence_id ON re_evidence(evidence_id);
CREATE TABLE IF NOT EXISTS re_spills (
  handle TEXT PRIMARY KEY,
  path TEXT NOT NULL,
  tool TEXT NOT NULL,
  target_hash TEXT,
  bytes INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS re_facts (
  id INTEGER PRIMARY KEY,
  target_hash TEXT NOT NULL,
  kind TEXT NOT NULL,
  key TEXT NOT NULL,
  value TEXT NOT NULL,
  status TEXT NOT NULL,
  evidence_id TEXT,
  run_id TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  stale INTEGER NOT NULL DEFAULT 0,
  stale_reason TEXT,
  UNIQUE (target_hash, kind, key)
);
CREATE TABLE IF NOT EXISTS re_crashes (
  id INTEGER PRIMARY KEY,
  signature TEXT NOT NULL UNIQUE,
  target_hash TEXT,
  exception_code INTEGER NOT NULL,
  exception_name TEXT NOT NULL,
  module TEXT NOT NULL,
  rva INTEGER NOT NULL,
  root_cause TEXT,
  fix_status TEXT NOT NULL DEFAULT 'open',
  dump_path TEXT,
  count INTEGER NOT NULL DEFAULT 1,
  run_id TEXT,
  first_seen INTEGER NOT NULL,
  last_seen INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS re_crashes_module ON re_crashes(module, rva);
";

/// Longest stored fact value and finding. Longer text belongs in a scratch file.
pub const RE_VALUE_CHARS: usize = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReFactKind {
    /// A name for an address: `0x140012a40` = `Player::Update`.
    Symbol,
    /// A struct layout: `Player` = `+0x10 hp:f32, +0x18 pos:vec3`.
    Struct,
    /// One field or global: `Player.hp` = `+0x10 f32`.
    Offset,
    /// A short conclusion about behavior.
    Finding,
    Note,
}

text_enum!(ReFactKind {
    Symbol => "symbol",
    Struct => "struct",
    Offset => "offset",
    Finding => "finding",
    Note => "note",
});

/// How sure a fact is. A stronger status is never overwritten by a weaker one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReStatus {
    /// Seen directly in tool output.
    Observed,
    /// Reasoned from observations, not checked.
    Inferred,
    /// Checked, for example against a second function or at run time.
    Confirmed,
    /// Shown to be wrong. Kept so the claim is not made again.
    Refuted,
}

text_enum!(ReStatus {
    Observed => "observed",
    Inferred => "inferred",
    Confirmed => "confirmed",
    Refuted => "refuted",
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FixStatus {
    Open,
    Diagnosed,
    Fixed,
    WontFix,
}

text_enum!(FixStatus {
    Open => "open",
    Diagnosed => "diagnosed",
    Fixed => "fixed",
    WontFix => "wontfix",
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReTarget {
    pub hash: String,
    pub path: String,
    pub kind: String,
    pub arch: Option<String>,
    pub size: u64,
}

/// A stored target with its first and last seen times.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReTargetSeen {
    pub target: ReTarget,
    pub first_seen: i64,
    pub last_seen: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReFact {
    pub id: i64,
    pub target_hash: String,
    pub kind: ReFactKind,
    pub key: String,
    pub value: String,
    pub status: ReStatus,
    pub evidence_id: Option<String>,
    pub run_id: Option<String>,
    pub updated_at: i64,
    pub stale: bool,
    pub stale_reason: Option<String>,
}

impl ReFact {
    /// One short line: `symbol 0x140012a40 = Player::Update (confirmed, ev_3f9a…)`.
    pub fn line(&self) -> String {
        let mut line = format!(
            "{} {} = {} ({}",
            self.kind,
            self.key,
            clip(&self.value, 160),
            self.status
        );
        if let Some(ev) = &self.evidence_id {
            line.push_str(&format!(", {}", clip(ev, 14)));
        }
        line.push(')');
        if self.stale {
            line.push_str(" [old version]");
        }
        line
    }
}

/// A fact to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFact<'a> {
    pub target_hash: &'a str,
    pub kind: ReFactKind,
    pub key: &'a str,
    pub value: &'a str,
    pub status: ReStatus,
    pub evidence_id: Option<&'a str>,
    pub run_id: Option<&'a str>,
}

/// What recording a fact did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FactOutcome {
    Inserted,
    Updated,
    /// The same value at the same status, or a weaker claim about a confirmed fact.
    Kept,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReEvidence {
    pub target_hash: String,
    pub evidence_id: String,
    pub tool: String,
    pub summary: String,
    pub handle: Option<String>,
    pub run_id: Option<String>,
}

/// What identifies a crash: where it faulted and how.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct CrashSignature {
    pub module: String,
    pub rva: u64,
    pub exception_code: u32,
}

impl CrashSignature {
    /// `game.dll+0x1a2b3c:c0000005`, with the module name lowercased and without its
    /// folder, so the same crash on another machine gets the same signature.
    pub fn key(&self) -> String {
        let name = self
            .module
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(&self.module)
            .to_ascii_lowercase();
        format!("{name}+{:#x}:{:08x}", self.rva, self.exception_code)
    }
}

impl fmt::Display for CrashSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.key())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCrash<'a> {
    pub signature: &'a CrashSignature,
    pub exception_name: &'a str,
    pub target_hash: Option<&'a str>,
    pub dump_path: Option<&'a str>,
    pub run_id: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CrashRecord {
    pub id: i64,
    pub signature: String,
    pub target_hash: Option<String>,
    pub exception_code: u32,
    pub exception_name: String,
    pub module: String,
    pub rva: u64,
    pub root_cause: Option<String>,
    pub fix_status: FixStatus,
    pub dump_path: Option<String>,
    /// How many times it was seen.
    pub count: u32,
    pub run_id: Option<String>,
    pub first_seen: i64,
    pub last_seen: i64,
}

impl CrashRecord {
    pub fn line(&self) -> String {
        let mut line = format!(
            "crash {} {} x{} [{}]",
            self.signature, self.exception_name, self.count, self.fix_status
        );
        if let Some(cause) = &self.root_cause {
            line.push_str(&format!(": {}", clip(cause, 160)));
        }
        line
    }
}

/// Counts for one target.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReTargetSummary {
    pub facts: usize,
    pub confirmed: usize,
    pub evidence: usize,
    pub crashes: usize,
    pub open_crashes: usize,
}

/// A key in its stored form: trimmed and lowercased, with hex addresses written without
/// leading zeros, so `0x00401000` and `0x401000` are the same symbol.
pub fn normalize_key(key: &str) -> String {
    key.split_whitespace()
        .map(|word| {
            let lower = word.to_ascii_lowercase();
            match lower.strip_prefix("0x") {
                Some(hex) if !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()) => {
                    let trimmed = hex.trim_start_matches('0');
                    format!("0x{}", if trimmed.is_empty() { "0" } else { trimmed })
                }
                _ => lower,
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn fact_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ReFact> {
    let kind: String = row.get(2)?;
    let status: String = row.get(5)?;
    Ok(ReFact {
        id: row.get(0)?,
        target_hash: row.get(1)?,
        kind: ReFactKind::parse(&kind).unwrap_or(ReFactKind::Note),
        key: row.get(3)?,
        value: row.get(4)?,
        status: ReStatus::parse(&status).unwrap_or(ReStatus::Observed),
        evidence_id: row.get(6)?,
        run_id: row.get(7)?,
        updated_at: row.get(8)?,
        stale: row.get::<_, i64>(9)? != 0,
        stale_reason: row.get(10)?,
    })
}

const FACT_COLUMNS: &str = "id, target_hash, kind, key, value, status, evidence_id, run_id, updated_at, stale, stale_reason";

fn crash_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CrashRecord> {
    let fix: String = row.get(9)?;
    Ok(CrashRecord {
        id: row.get(0)?,
        signature: row.get(1)?,
        target_hash: row.get(2)?,
        exception_code: row.get::<_, i64>(3)? as u32,
        exception_name: row.get(4)?,
        module: row.get(5)?,
        rva: row.get::<_, i64>(6)? as u64,
        root_cause: row.get(7)?,
        dump_path: row.get(8)?,
        fix_status: FixStatus::parse(&fix).unwrap_or(FixStatus::Open),
        count: row.get::<_, i64>(10)? as u32,
        first_seen: row.get(11)?,
        last_seen: row.get(12)?,
        run_id: row.get(13)?,
    })
}

const CRASH_COLUMNS: &str = "id, signature, target_hash, exception_code, exception_name, module, rva, root_cause, dump_path, fix_status, count, first_seen, last_seen, run_id";

impl SqliteStore {
    /// Records that a target was seen, and by which run. Also links it into a game
    /// profile and returns what that changed.
    pub fn re_upsert_target_linked(
        &self,
        target: &ReTarget,
        run_id: Option<&str>,
    ) -> Result<crate::TargetLink, MemoryError> {
        let now = self.clock.now_ms();
        self.conn
            .execute(
                "INSERT INTO re_targets (hash, path, kind, arch, size, first_seen, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
                 ON CONFLICT(hash) DO UPDATE SET path = ?2, kind = ?3, arch = ?4, size = ?5, last_seen = ?6",
                params![
                    target.hash,
                    target.path,
                    target.kind,
                    target.arch,
                    target.size as i64,
                    now
                ],
            )
            .map_err(backend)?;
        if let Some(run) = run_id {
            self.re_touch_target(&target.hash, run)?;
        }
        self.link_target_to_game(target)
    }

    /// Records that a target was seen, and by which run.
    pub fn re_upsert_target(
        &self,
        target: &ReTarget,
        run_id: Option<&str>,
    ) -> Result<(), MemoryError> {
        self.re_upsert_target_linked(target, run_id).map(|_| ())
    }

    /// Every stored target, oldest first, with when it was seen.
    pub fn re_all_targets(&self) -> Result<Vec<ReTargetSeen>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT hash, path, kind, arch, size, first_seen, last_seen FROM re_targets ORDER BY last_seen, hash",
            )
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![], |row| {
                Ok(ReTargetSeen {
                    target: ReTarget {
                        hash: row.get(0)?,
                        path: row.get(1)?,
                        kind: row.get(2)?,
                        arch: row.get(3)?,
                        size: row.get::<_, i64>(4)? as u64,
                    },
                    first_seen: row.get(5)?,
                    last_seen: row.get(6)?,
                })
            })
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    /// The newest target a run touched, from `re_target_runs`.
    pub fn re_latest_target_for_run(&self, run_id: &str) -> Result<Option<ReTarget>, MemoryError> {
        self.conn
            .query_row(
                "SELECT t.hash, t.path, t.kind, t.arch, t.size FROM re_target_runs r
                 JOIN re_targets t ON t.hash = r.target_hash
                 WHERE r.run_id = ?1 ORDER BY r.at DESC, r.rowid DESC LIMIT 1",
                params![run_id],
                |row| {
                    Ok(ReTarget {
                        hash: row.get(0)?,
                        path: row.get(1)?,
                        kind: row.get(2)?,
                        arch: row.get(3)?,
                        size: row.get::<_, i64>(4)? as u64,
                    })
                },
            )
            .optional()
            .map_err(backend)
    }

    /// Facts learned in one run, across every target.
    pub fn re_facts_for_run(&self, run_id: &str) -> Result<Vec<ReFact>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {FACT_COLUMNS} FROM re_facts WHERE run_id = ?1 ORDER BY id"
            ))
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![run_id], fact_from_row)
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    /// Crashes seen in one run, across every target.
    pub fn re_crashes_for_run(&self, run_id: &str) -> Result<Vec<CrashRecord>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {CRASH_COLUMNS} FROM re_crashes WHERE run_id = ?1 ORDER BY id"
            ))
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![run_id], crash_from_row)
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    /// Marks every fact of a target stale, for example when a newer version is current.
    /// Returns how many facts changed.
    pub fn re_mark_target_facts_stale(
        &self,
        target_hash: &str,
        reason: &str,
    ) -> Result<usize, MemoryError> {
        let now = self.clock.now_ms();
        self.conn
            .execute(
                "UPDATE re_facts SET stale = 1, stale_reason = ?2, updated_at = ?3 WHERE target_hash = ?1 AND stale = 0",
                params![target_hash, clip(reason, RE_VALUE_CHARS), now],
            )
            .map_err(backend)
    }

    /// Confirms, refutes, or marks stale one RE fact. Returns false for an unknown id.
    pub fn re_set_fact_state(&self, id: i64, op: &str) -> Result<bool, MemoryError> {
        let now = self.clock.now_ms();
        let changed = match op {
            "confirm" => self
                .conn
                .execute(
                    "UPDATE re_facts SET status = 'confirmed', stale = 0, stale_reason = NULL, updated_at = ?2 WHERE id = ?1",
                    params![id, now],
                )
                .map_err(backend)?,
            "refute" => self
                .conn
                .execute(
                    "UPDATE re_facts SET status = 'refuted', updated_at = ?2 WHERE id = ?1",
                    params![id, now],
                )
                .map_err(backend)?,
            "stale" => self
                .conn
                .execute(
                    "UPDATE re_facts SET stale = 1, stale_reason = 'marked stale in the app', updated_at = ?2 WHERE id = ?1",
                    params![id, now],
                )
                .map_err(backend)?,
            _ => return Ok(false),
        };
        Ok(changed > 0)
    }

    fn re_touch_target(&self, hash: &str, run_id: &str) -> Result<(), MemoryError> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO re_target_runs (target_hash, run_id, at) VALUES (?1, ?2, ?3)",
                params![hash, run_id, self.clock.now_ms()],
            )
            .map_err(backend)?;
        Ok(())
    }

    pub fn re_target(&self, hash: &str) -> Result<Option<ReTarget>, MemoryError> {
        self.conn
            .query_row(
                "SELECT hash, path, kind, arch, size FROM re_targets WHERE hash = ?1",
                params![hash],
                |row| {
                    Ok(ReTarget {
                        hash: row.get(0)?,
                        path: row.get(1)?,
                        kind: row.get(2)?,
                        arch: row.get(3)?,
                        size: row.get::<_, i64>(4)? as u64,
                    })
                },
            )
            .optional()
            .map_err(backend)
    }

    /// Indexes a REA evidence id. Returns false when it was already indexed for the
    /// target; a later handle fills in a missing one.
    pub fn re_add_evidence(&self, evidence: &ReEvidence) -> Result<bool, MemoryError> {
        let inserted = self
            .conn
            .execute(
                "INSERT OR IGNORE INTO re_evidence (target_hash, evidence_id, tool, summary, handle, run_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    evidence.target_hash,
                    evidence.evidence_id,
                    evidence.tool,
                    clip(&evidence.summary, 240),
                    evidence.handle,
                    evidence.run_id,
                    self.clock.now_ms()
                ],
            )
            .map_err(backend)?
            > 0;
        if !inserted && evidence.handle.is_some() {
            self.conn
                .execute(
                    "UPDATE re_evidence SET handle = ?3 WHERE target_hash = ?1 AND evidence_id = ?2 AND handle IS NULL",
                    params![evidence.target_hash, evidence.evidence_id, evidence.handle],
                )
                .map_err(backend)?;
        }
        if let Some(run) = &evidence.run_id {
            self.re_touch_target(&evidence.target_hash, run)?;
        }
        Ok(inserted)
    }

    /// An indexed evidence id, from any target.
    pub fn re_find_evidence(&self, evidence_id: &str) -> Result<Option<ReEvidence>, MemoryError> {
        self.conn
            .query_row(
                "SELECT target_hash, evidence_id, tool, summary, handle, run_id FROM re_evidence
                 WHERE evidence_id = ?1 ORDER BY handle IS NULL, id DESC LIMIT 1",
                params![evidence_id],
                |row| {
                    Ok(ReEvidence {
                        target_hash: row.get(0)?,
                        evidence_id: row.get(1)?,
                        tool: row.get(2)?,
                        summary: row.get(3)?,
                        handle: row.get(4)?,
                        run_id: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(backend)
    }

    pub fn re_evidence_for(
        &self,
        target_hash: &str,
        limit: usize,
    ) -> Result<Vec<ReEvidence>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT target_hash, evidence_id, tool, summary, handle, run_id FROM re_evidence
                 WHERE target_hash = ?1 ORDER BY id DESC LIMIT ?2",
            )
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![target_hash, limit as i64], |row| {
                Ok(ReEvidence {
                    target_hash: row.get(0)?,
                    evidence_id: row.get(1)?,
                    tool: row.get(2)?,
                    summary: row.get(3)?,
                    handle: row.get(4)?,
                    run_id: row.get(5)?,
                })
            })
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    /// Remembers where a spilled result was written, so any run sharing this store (a
    /// planner reading an executor's output, say) can read it by handle.
    pub fn re_record_spill(
        &self,
        handle: &str,
        path: &str,
        tool: &str,
        target_hash: Option<&str>,
        bytes: usize,
    ) -> Result<(), MemoryError> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO re_spills (handle, path, tool, target_hash, bytes, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![handle, path, tool, target_hash, bytes as i64, self.clock.now_ms()],
            )
            .map_err(backend)?;
        Ok(())
    }

    pub fn re_spill_path(&self, handle: &str) -> Result<Option<String>, MemoryError> {
        self.conn
            .query_row(
                "SELECT path FROM re_spills WHERE handle = ?1",
                params![handle],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)
    }

    /// Records a fact, deduplicated by target, kind, and normalized key. A confirmed fact
    /// keeps its value against weaker claims; a refutation always lands.
    pub fn re_note_fact(&self, fact: &NewFact<'_>) -> Result<(i64, FactOutcome), MemoryError> {
        let key = normalize_key(fact.key);
        if key.is_empty() {
            return Err(MemoryError::Backend("a fact needs a key".into()));
        }
        let value = clip(fact.value.trim(), RE_VALUE_CHARS);
        let now = self.clock.now_ms();
        let existing: Option<(i64, String, String)> = self
            .conn
            .query_row(
                "SELECT id, value, status FROM re_facts WHERE target_hash = ?1 AND kind = ?2 AND key = ?3",
                params![fact.target_hash, fact.kind.as_str(), key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(backend)?;
        if let Some(run) = fact.run_id {
            self.re_touch_target(fact.target_hash, run)?;
        }
        let Some((id, old_value, old_status)) = existing else {
            self.conn
                .execute(
                    "INSERT INTO re_facts (target_hash, kind, key, value, status, evidence_id, run_id, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                    params![
                        fact.target_hash,
                        fact.kind.as_str(),
                        key,
                        value,
                        fact.status.as_str(),
                        fact.evidence_id,
                        fact.run_id,
                        now
                    ],
                )
                .map_err(backend)?;
            return Ok((self.conn.last_insert_rowid(), FactOutcome::Inserted));
        };
        let old_status = ReStatus::parse(&old_status).unwrap_or(ReStatus::Observed);
        let weaker = fact.status != ReStatus::Refuted
            && old_status == ReStatus::Confirmed
            && fact.status != ReStatus::Confirmed;
        if weaker || (old_value == value && old_status == fact.status) {
            return Ok((id, FactOutcome::Kept));
        }
        self.conn
            .execute(
                "UPDATE re_facts SET value = ?2, status = ?3, evidence_id = COALESCE(?4, evidence_id),
                 run_id = COALESCE(?5, run_id), updated_at = ?6 WHERE id = ?1",
                params![
                    id,
                    value,
                    fact.status.as_str(),
                    fact.evidence_id,
                    fact.run_id,
                    now
                ],
            )
            .map_err(backend)?;
        Ok((id, FactOutcome::Updated))
    }

    /// Facts about a target, strongest and newest first. `query` matches key or value.
    /// Refuted facts come last, so they are seen but not mistaken for current ones.
    pub fn re_facts(
        &self,
        target_hash: &str,
        kind: Option<ReFactKind>,
        query: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ReFact>, MemoryError> {
        let pattern = query.map(|q| format!("%{}%", q.trim().to_ascii_lowercase()));
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {FACT_COLUMNS} FROM re_facts
                 WHERE target_hash = ?1
                   AND (?2 IS NULL OR kind = ?2)
                   AND (?3 IS NULL OR key LIKE ?3 OR lower(value) LIKE ?3)
                 ORDER BY CASE status WHEN 'confirmed' THEN 0 WHEN 'inferred' THEN 1 WHEN 'observed' THEN 2 ELSE 3 END,
                          updated_at DESC, id DESC
                 LIMIT ?4"
            ))
            .map_err(backend)?;
        let rows = stmt
            .query_map(
                params![target_hash, kind.map(|k| k.as_str()), pattern, limit as i64],
                fact_from_row,
            )
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    /// Records a crash, or counts it again when its signature is known. A diagnosis
    /// already given is kept.
    pub fn re_record_crash(&self, crash: &NewCrash<'_>) -> Result<CrashRecord, MemoryError> {
        let key = crash.signature.key();
        let now = self.clock.now_ms();
        self.conn
            .execute(
                "INSERT INTO re_crashes (signature, target_hash, exception_code, exception_name, module, rva, dump_path, run_id, first_seen, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
                 ON CONFLICT(signature) DO UPDATE SET count = count + 1, last_seen = ?9,
                   dump_path = COALESCE(?7, dump_path), target_hash = COALESCE(?2, target_hash),
                   run_id = COALESCE(?8, run_id)",
                params![
                    key,
                    crash.target_hash,
                    crash.signature.exception_code as i64,
                    crash.exception_name,
                    crash.signature.module,
                    crash.signature.rva as i64,
                    crash.dump_path,
                    crash.run_id,
                    now
                ],
            )
            .map_err(backend)?;
        self.re_crash(&key)?
            .ok_or_else(|| MemoryError::Backend("the crash was not stored".into()))
    }

    pub fn re_crash(&self, signature: &str) -> Result<Option<CrashRecord>, MemoryError> {
        self.conn
            .query_row(
                &format!("SELECT {CRASH_COLUMNS} FROM re_crashes WHERE signature = ?1"),
                params![signature],
                crash_from_row,
            )
            .optional()
            .map_err(backend)
    }

    /// Sets a crash's root cause and fix status. Returns false for an unknown signature.
    pub fn re_set_crash_diagnosis(
        &self,
        signature: &str,
        root_cause: Option<&str>,
        fix_status: FixStatus,
    ) -> Result<bool, MemoryError> {
        let changed = self
            .conn
            .execute(
                "UPDATE re_crashes SET root_cause = COALESCE(?2, root_cause), fix_status = ?3 WHERE signature = ?1",
                params![
                    signature,
                    root_cause.map(|c| clip(c.trim(), RE_VALUE_CHARS)),
                    fix_status.as_str()
                ],
            )
            .map_err(backend)?;
        Ok(changed > 0)
    }

    /// Crashes, newest first: all of them, or those of one target or module. A module
    /// matches by file name, case ignored.
    pub fn re_crashes(
        &self,
        target_hash: Option<&str>,
        module: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CrashRecord>, MemoryError> {
        let module = module.map(|m| {
            m.rsplit(['\\', '/'])
                .next()
                .unwrap_or(m)
                .to_ascii_lowercase()
        });
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {CRASH_COLUMNS} FROM re_crashes
                 WHERE (?1 IS NULL OR target_hash = ?1) AND (?2 IS NULL OR signature LIKE ?2 || '+%')
                 ORDER BY last_seen DESC, id DESC LIMIT ?3"
            ))
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![target_hash, module, limit as i64], crash_from_row)
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    pub fn re_target_summary(&self, target_hash: &str) -> Result<ReTargetSummary, MemoryError> {
        let count = |sql: &str| -> Result<usize, MemoryError> {
            self.conn
                .query_row(sql, params![target_hash], |row| row.get::<_, i64>(0))
                .map(|n| n as usize)
                .map_err(backend)
        };
        Ok(ReTargetSummary {
            facts: count("SELECT COUNT(*) FROM re_facts WHERE target_hash = ?1")?,
            confirmed: count(
                "SELECT COUNT(*) FROM re_facts WHERE target_hash = ?1 AND status = 'confirmed'",
            )?,
            evidence: count("SELECT COUNT(*) FROM re_evidence WHERE target_hash = ?1")?,
            crashes: count("SELECT COUNT(*) FROM re_crashes WHERE target_hash = ?1")?,
            open_crashes: count(
                "SELECT COUNT(*) FROM re_crashes WHERE target_hash = ?1 AND fix_status IN ('open', 'diagnosed')",
            )?,
        })
    }

    /// Short lines for what a run learned about the binaries it touched, strongest
    /// first, for the brief after a compaction. Empty for a run that did no reverse
    /// engineering, at the cost of one indexed query.
    pub fn re_digest_lines(&self, run_id: &str, max: usize) -> Result<Vec<String>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare("SELECT target_hash FROM re_target_runs WHERE run_id = ?1 ORDER BY at")
            .map_err(backend)?;
        let hashes: Vec<String> = stmt
            .query_map(params![run_id], |row| row.get(0))
            .map_err(backend)?
            .collect::<Result<_, _>>()
            .map_err(backend)?;
        let mut lines = Vec::new();
        for hash in hashes {
            if lines.len() >= max {
                break;
            }
            let short = &hash[..hash.len().min(12)];
            let name = self
                .re_target(&hash)?
                .map(|t| {
                    t.path
                        .rsplit(['\\', '/'])
                        .next()
                        .unwrap_or(&t.path)
                        .to_string()
                })
                .unwrap_or_default();
            let summary = self.re_target_summary(&hash)?;
            lines.push(format!(
                "target {name} sha256:{short}: {} facts ({} confirmed), {} evidence ids, {} open crashes",
                summary.facts, summary.confirmed, summary.evidence, summary.open_crashes
            ));
            for fact in self.re_facts(&hash, None, None, max)? {
                if lines.len() >= max {
                    break;
                }
                if fact.status != ReStatus::Refuted {
                    lines.push(format!("  {}", fact.line()));
                }
            }
            for crash in self.re_crashes(Some(&hash), None, 3)? {
                if lines.len() >= max {
                    break;
                }
                lines.push(format!("  {}", crash.line()));
            }
        }
        Ok(lines)
    }
}
