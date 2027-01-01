//! Reverse engineering evidence, kept by target binary hash.
//!
//! What a run learns about a binary (REA evidence ids, confirmed symbols, struct
//! layouts, offsets, short findings) and the crashes it diagnoses outlive the
//! conversation: they survive compaction, are shared by a planner and its parallel
//! executors through the same database file, and greet the next run that probes the same
//! binary. Facts are deduplicated by target, kind, and normalized key; a confirmed fact
//! is never overwritten by a weaker claim. Every claim is also kept as a revision with its
//! own evidence, so `re_facts` holds the current claim and `re_fact_revisions` how it got
//! there, including claims that did not land and ones that contradict each other. Crashes are deduplicated by target and signature
//! (faulting module, RVA, and exception code), so a crash seen again on the same build is
//! counted, not filed twice. Per-run observations remain attached to their original target.
//!
//! The tables are created with `IF NOT EXISTS` and do not change the schema version.

use crate::matching::FactQuery;
use crate::sqlite::backend;
use crate::{MemoryError, SqliteStore};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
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
CREATE TABLE IF NOT EXISTS re_fact_revisions (
  id INTEGER PRIMARY KEY,
  fact_id INTEGER NOT NULL,
  value TEXT NOT NULL,
  status TEXT NOT NULL,
  evidence_id TEXT,
  run_id TEXT,
  applied INTEGER NOT NULL,
  conflicts_with INTEGER,
  settles INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS re_fact_revisions_fact ON re_fact_revisions(fact_id, id);
CREATE TABLE IF NOT EXISTS re_crashes (
  id INTEGER PRIMARY KEY,
  signature TEXT NOT NULL,
  target_hash TEXT,
  identity_key TEXT NOT NULL UNIQUE,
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
CREATE TABLE IF NOT EXISTS re_fact_observations (
  fact_id INTEGER NOT NULL,
  target_hash TEXT NOT NULL,
  run_id TEXT NOT NULL,
  at INTEGER NOT NULL,
  PRIMARY KEY (fact_id, target_hash, run_id)
);
CREATE INDEX IF NOT EXISTS re_fact_observations_run ON re_fact_observations(run_id, target_hash);
CREATE TABLE IF NOT EXISTS re_crash_observations (
  crash_id INTEGER NOT NULL,
  target_hash TEXT NOT NULL,
  run_id TEXT NOT NULL,
  at INTEGER NOT NULL,
  PRIMARY KEY (crash_id, target_hash, run_id)
);
CREATE INDEX IF NOT EXISTS re_crash_observations_run ON re_crash_observations(run_id, target_hash);
";

const CRASH_TABLE: &str = "
CREATE TABLE re_crashes (
  id INTEGER PRIMARY KEY,
  signature TEXT NOT NULL,
  target_hash TEXT,
  identity_key TEXT NOT NULL UNIQUE,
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
)";

/// Longest stored fact value and finding. Longer text belongs in a scratch file.
pub const RE_VALUE_CHARS: usize = 600;
/// Binaries after the first that keep a line of their own in a run's digest.
const DIGEST_OTHER_TARGETS: usize = 3;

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
    /// A confirmed claim contradicts this one and nothing has settled it yet. Both are in
    /// [`SqliteStore::re_fact_history`].
    pub conflict: bool,
}

/// One claim made about a fact. Revisions are only ever added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReFactRevision {
    pub id: i64,
    pub fact_id: i64,
    pub value: String,
    pub status: ReStatus,
    /// The evidence given with this claim, never one carried over from another.
    pub evidence_id: Option<String>,
    pub run_id: Option<String>,
    /// Whether the claim became the current one, or was only kept for the record.
    pub applied: bool,
    /// The revision that stood when this one contradicted it.
    pub conflicts_with: Option<i64>,
    pub created_at: i64,
}

impl ReFactRevision {
    /// One short line: `+0x10 f32 (confirmed, ev_3f9a…)`.
    pub fn line(&self) -> String {
        claim_text(&self.value, self.status, self.evidence_id.as_deref())
    }
}

fn claim_text(value: &str, status: ReStatus, evidence_id: Option<&str>) -> String {
    let mut text = format!("{} ({status}", clip(value, 160));
    if let Some(ev) = evidence_id {
        text.push_str(&format!(", {}", clip(ev, 14)));
    }
    text.push(')');
    text
}

impl ReFact {
    /// One short line: `symbol 0x140012a40 = Player::Update (confirmed, ev_3f9a…)`.
    pub fn line(&self) -> String {
        let claim = claim_text(&self.value, self.status, self.evidence_id.as_deref());
        let mut line = format!("{} {} = {claim}", self.kind, self.key);
        if self.stale {
            line.push_str(" [old version]");
        }
        if self.conflict {
            line.push_str(" [conflict]");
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
    /// The same claim again, or one too weak to change a confirmed or refuted fact.
    Kept,
    /// A confirmed claim that contradicts a confirmed or refuted one. Both are kept: a
    /// second confirmed value becomes current, a refutation stands.
    Conflict,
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

/// A result too large to send whole, kept in a file and read back by its handle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReSpill {
    pub handle: String,
    pub path: String,
    /// The tool that made it and what it was asked for.
    pub tool: String,
    pub target_hash: Option<String>,
    pub bytes: usize,
}

impl ReSpill {
    /// One short line: `rs_3f9a0c12d4e5 re_decompile pseudocode Player::Update, 48 KB`.
    pub fn line(&self) -> String {
        format!(
            "{} {}, {} KB",
            self.handle,
            clip(&self.tool, 80),
            self.bytes.div_ceil(1024)
        )
    }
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

pub(crate) fn clip(text: &str, max: usize) -> String {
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
        conflict: row.get(11)?,
    })
}

/// The last column is true while a conflict has no later revision that settles it.
const FACT_COLUMNS: &str = "id, target_hash, kind, key, value, status, evidence_id, run_id, updated_at, stale, stale_reason,
 EXISTS (SELECT 1 FROM re_fact_revisions r WHERE r.fact_id = re_facts.id AND r.conflicts_with IS NOT NULL
         AND NOT EXISTS (SELECT 1 FROM re_fact_revisions s WHERE s.fact_id = r.fact_id AND s.settles = 1 AND s.id >= r.id))";

fn revision_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ReFactRevision> {
    let status: String = row.get(3)?;
    Ok(ReFactRevision {
        id: row.get(0)?,
        fact_id: row.get(1)?,
        value: row.get(2)?,
        status: ReStatus::parse(&status).unwrap_or(ReStatus::Observed),
        evidence_id: row.get(4)?,
        run_id: row.get(5)?,
        applied: row.get(6)?,
        conflicts_with: row.get(7)?,
        created_at: row.get(8)?,
    })
}

/// A claim about a stored fact, trimmed and clipped.
struct Claim<'a> {
    value: &'a str,
    status: ReStatus,
    evidence_id: Option<&'a str>,
    run_id: Option<&'a str>,
}

/// What a revision did to the fact it is about.
#[derive(Default)]
struct Effect {
    applied: bool,
    conflicts_with: Option<i64>,
    /// Closes the conflicts before it: a refutation, its reversal, or a person's choice.
    settles: bool,
}

fn add_revision(
    conn: &Connection,
    fact_id: i64,
    claim: &Claim<'_>,
    effect: &Effect,
    now: i64,
) -> Result<i64, MemoryError> {
    conn.execute(
        "INSERT INTO re_fact_revisions (fact_id, value, status, evidence_id, run_id, applied, conflicts_with, settles, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            fact_id,
            claim.value,
            claim.status.as_str(),
            claim.evidence_id,
            claim.run_id,
            effect.applied,
            effect.conflicts_with,
            effect.settles,
            now
        ],
    )
    .map_err(backend)?;
    Ok(conn.last_insert_rowid())
}

/// The revision behind a fact's current claim. A claim written before revisions existed,
/// or by a build without them, gets its revision here, before anything replaces it.
fn standing_revision(conn: &Connection, fact: &ReFact) -> Result<i64, MemoryError> {
    let latest: Option<(i64, String, String)> = conn
        .query_row(
            "SELECT id, value, status FROM re_fact_revisions
             WHERE fact_id = ?1 AND applied = 1 ORDER BY id DESC LIMIT 1",
            params![fact.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(backend)?;
    if let Some((id, value, status)) = latest
        && value == fact.value
        && status == fact.status.as_str()
    {
        return Ok(id);
    }
    let claim = Claim {
        value: &fact.value,
        status: fact.status,
        evidence_id: fact.evidence_id.as_deref(),
        run_id: fact.run_id.as_deref(),
    };
    let effect = Effect {
        applied: true,
        ..Effect::default()
    };
    add_revision(conn, fact.id, &claim, &effect, fact.updated_at)
}

/// True when a claim may reverse the refutation at revision `refuted`: it is confirmed, by
/// evidence that was not already on record when the fact was refuted.
fn outweighs_refutation(
    conn: &Connection,
    fact_id: i64,
    refuted: i64,
    claim: &Claim<'_>,
) -> Result<bool, MemoryError> {
    let Some(evidence) = claim.evidence_id else {
        return Ok(false);
    };
    if claim.status != ReStatus::Confirmed {
        return Ok(false);
    }
    conn.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM re_fact_revisions WHERE fact_id = ?1 AND id <= ?2 AND evidence_id = ?3)",
        params![fact_id, refuted, evidence],
        |row| row.get(0),
    )
    .map_err(backend)
}

/// Records a claim about an existing fact, and makes it the current one unless the fact
/// already stands on something stronger. Runs inside the caller's write transaction.
fn revise_fact(
    conn: &Connection,
    fact: &ReFact,
    claim: &Claim<'_>,
    now: i64,
) -> Result<FactOutcome, MemoryError> {
    let standing = standing_revision(conn, fact)?;
    let same_value = fact.value == claim.value;
    let new_evidence =
        claim.evidence_id.is_some() && claim.evidence_id != fact.evidence_id.as_deref();
    if same_value && fact.status == claim.status && !fact.stale && !new_evidence {
        return Ok(FactOutcome::Kept);
    }
    let confirmed = claim.status == ReStatus::Confirmed;
    // The last thing settled about this very value, which may not be the current one.
    let value_last: Option<(i64, bool)> = conn
        .query_row(
            "SELECT id, status = 'refuted' FROM re_fact_revisions
             WHERE fact_id = ?1 AND value = ?2 AND (applied = 1 OR settles = 1)
             ORDER BY id DESC LIMIT 1",
            params![fact.id, claim.value],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(backend)?;
    if claim.status == ReStatus::Refuted
        && fact.status == ReStatus::Confirmed
        && !same_value
        && let Some((_, refuted)) = value_last
    {
        // An earlier value is refuted, not the confirmed one that replaced it.
        if refuted {
            return Ok(FactOutcome::Kept);
        }
        let effect = Effect {
            settles: true,
            ..Effect::default()
        };
        add_revision(conn, fact.id, claim, &effect, now)?;
        return Ok(FactOutcome::Updated);
    }
    let refutation = if claim.status == ReStatus::Refuted {
        None
    } else if fact.status == ReStatus::Refuted {
        Some(standing)
    } else {
        value_last.and_then(|(id, refuted)| refuted.then_some(id))
    };
    let too_weak = match refutation {
        Some(refuted) => !outweighs_refutation(conn, fact.id, refuted, claim)?,
        None => fact.status == ReStatus::Confirmed && claim.status < ReStatus::Confirmed,
    };
    if too_weak {
        let against = refutation.unwrap_or(standing);
        // Repeating a claim that did not land adds nothing.
        let known = conn
            .query_row(
                "SELECT 1 FROM re_fact_revisions
                 WHERE fact_id = ?1 AND id > ?2 AND applied = 0 AND value = ?3 AND status = ?4 AND evidence_id IS ?5",
                params![
                    fact.id,
                    against,
                    claim.value,
                    claim.status.as_str(),
                    claim.evidence_id
                ],
                |_| Ok(()),
            )
            .optional()
            .map_err(backend)?
            .is_some();
        if !known {
            let effect = Effect {
                conflicts_with: confirmed.then_some(against),
                ..Effect::default()
            };
            add_revision(conn, fact.id, claim, &effect, now)?;
        }
        return Ok(if confirmed {
            FactOutcome::Conflict
        } else {
            FactOutcome::Kept
        });
    }
    let conflict = fact.status == ReStatus::Confirmed && confirmed && !same_value;
    let effect = Effect {
        applied: true,
        conflicts_with: conflict.then_some(standing),
        settles: fact.status == ReStatus::Refuted || claim.status == ReStatus::Refuted,
    };
    add_revision(conn, fact.id, claim, &effect, now)?;
    // Evidence and run carry over only while they still speak for the current claim.
    let same_side =
        same_value && (fact.status == ReStatus::Refuted) == (claim.status == ReStatus::Refuted);
    let carried = |old: &Option<String>| old.clone().filter(|_| same_side);
    conn.execute(
        "UPDATE re_facts SET value = ?2, status = ?3, evidence_id = ?4, run_id = ?5, updated_at = ?6,
         stale = 0, stale_reason = NULL WHERE id = ?1",
        params![
            fact.id,
            claim.value,
            claim.status.as_str(),
            claim
                .evidence_id
                .map(str::to_string)
                .or_else(|| carried(&fact.evidence_id)),
            claim
                .run_id
                .map(str::to_string)
                .or_else(|| carried(&fact.run_id)),
            now
        ],
    )
    .map_err(backend)?;
    Ok(if conflict {
        FactOutcome::Conflict
    } else {
        FactOutcome::Updated
    })
}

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

fn crash_identity(signature: &str, target_hash: Option<&str>) -> String {
    format!("{signature}\u{1f}{}", target_hash.unwrap_or(""))
}

/// Adds durable run/target provenance and moves crash identity from signature-only to
/// signature-plus-build. These are additive migrations so existing v4 stores keep their
/// schema version and all current rows.
pub(crate) fn migrate_re_knowledge(conn: &mut Connection) -> Result<(), MemoryError> {
    let has_identity = conn
        .query_row(
            "SELECT 1 FROM pragma_table_info('re_crashes') WHERE name = 'identity_key'",
            [],
            |_| Ok(()),
        )
        .optional()
        .map_err(backend)?
        .is_some();
    if !has_identity {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute_batch(
            "ALTER TABLE re_crashes RENAME TO re_crashes_signature_only;
             DROP INDEX IF EXISTS re_crashes_module;",
        )
        .map_err(backend)?;
        tx.execute_batch(CRASH_TABLE).map_err(backend)?;
        tx.execute(
            "INSERT INTO re_crashes (
               id, signature, target_hash, identity_key, exception_code, exception_name,
               module, rva, root_cause, fix_status, dump_path, count, run_id, first_seen, last_seen
             )
             SELECT id, signature, target_hash,
                    signature || char(31) || COALESCE(target_hash, ''),
                    exception_code, exception_name, module, rva, root_cause, fix_status,
                    dump_path, count, run_id, first_seen, last_seen
             FROM re_crashes_signature_only",
            [],
        )
        .map_err(backend)?;
        tx.execute_batch(
            "DROP TABLE re_crashes_signature_only;
             CREATE INDEX IF NOT EXISTS re_crashes_module ON re_crashes(module, rva);",
        )
        .map_err(backend)?;
        tx.commit().map_err(backend)?;
    }
    conn.execute(
        "INSERT OR IGNORE INTO re_fact_observations (fact_id, target_hash, run_id, at)
         SELECT id, target_hash, run_id, updated_at FROM re_facts WHERE run_id IS NOT NULL",
        [],
    )
    .map_err(backend)?;
    conn.execute(
        "INSERT OR IGNORE INTO re_crash_observations (crash_id, target_hash, run_id, at)
         SELECT id, COALESCE(target_hash, ''), run_id, last_seen FROM re_crashes
         WHERE run_id IS NOT NULL",
        [],
    )
    .map_err(backend)?;
    Ok(())
}

/// A line of a run's digest, and what a caller with still less room needs to know of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReDigestLine {
    /// A target, a fact, or a crash.
    Finding(String),
    /// The case under way, with its exact next action. `short` is for where that does not
    /// fit. This line goes before any other.
    Case {
        text: String,
        short: String,
    },
    CaseDetail(String),
    /// Says that `count` details of the case are left out.
    CaseOmitted {
        text: String,
        count: usize,
    },
}

impl ReDigestLine {
    pub fn into_text(self) -> String {
        match self {
            Self::Finding(text)
            | Self::Case { text, .. }
            | Self::CaseDetail(text)
            | Self::CaseOmitted { text, .. } => text,
        }
    }
}

pub(crate) fn immediate(conn: &Connection) -> Result<Transaction<'_>, MemoryError> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(backend)
}

pub(crate) fn touch_target(
    conn: &Connection,
    hash: &str,
    run_id: &str,
    at: i64,
) -> Result<(), MemoryError> {
    conn.execute(
        "INSERT INTO re_target_runs (target_hash, run_id, at) VALUES (?1, ?2, ?3)
         ON CONFLICT(target_hash, run_id) DO UPDATE SET at = MAX(at, excluded.at)",
        params![hash, run_id, at],
    )
    .map_err(backend)?;
    Ok(())
}

impl SqliteStore {
    /// Records that a target was seen, and by which run. Also links it into a game
    /// profile and returns what that changed.
    pub fn re_upsert_target_linked(
        &self,
        target: &ReTarget,
        run_id: Option<&str>,
    ) -> Result<crate::TargetLink, MemoryError> {
        let now = self.clock.now_ms();
        let tx = immediate(&self.conn)?;
        tx.execute(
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
            touch_target(&tx, &target.hash, run, now)?;
        }
        let link = SqliteStore::link_target_to_game_inner(&tx, target, now)?;
        tx.commit().map_err(backend)?;
        Ok(link)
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
                "SELECT {FACT_COLUMNS} FROM re_facts
                 WHERE id IN (SELECT fact_id FROM re_fact_observations WHERE run_id = ?1)
                 ORDER BY id"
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
                "SELECT {CRASH_COLUMNS} FROM re_crashes
                 WHERE id IN (SELECT crash_id FROM re_crash_observations WHERE run_id = ?1)
                 ORDER BY id"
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

    /// Confirms, refutes, or marks stale one RE fact. This is a person's decision, so it
    /// needs no evidence and settles any conflict. Returns false for an unknown id.
    pub fn re_set_fact_state(&self, id: i64, op: &str) -> Result<bool, MemoryError> {
        let now = self.clock.now_ms();
        let (status, update) = match op {
            "confirm" => (
                Some(ReStatus::Confirmed),
                "UPDATE re_facts SET status = 'confirmed', stale = 0, stale_reason = NULL, updated_at = ?2 WHERE id = ?1",
            ),
            // What supported the claim is not evidence against it.
            "refute" => (
                Some(ReStatus::Refuted),
                "UPDATE re_facts SET status = 'refuted', evidence_id = NULL, updated_at = ?2 WHERE id = ?1",
            ),
            "stale" => (
                None,
                "UPDATE re_facts SET stale = 1, stale_reason = 'marked stale in the app', updated_at = ?2 WHERE id = ?1",
            ),
            _ => return Ok(false),
        };
        let tx = immediate(&self.conn)?;
        let fact = tx
            .query_row(
                &format!("SELECT {FACT_COLUMNS} FROM re_facts WHERE id = ?1"),
                params![id],
                fact_from_row,
            )
            .optional()
            .map_err(backend)?;
        let Some(fact) = fact else {
            return Ok(false);
        };
        if let Some(status) = status {
            standing_revision(&tx, &fact)?;
            let claim = Claim {
                value: &fact.value,
                status,
                evidence_id: None,
                run_id: None,
            };
            let effect = Effect {
                applied: true,
                conflicts_with: None,
                settles: true,
            };
            add_revision(&tx, id, &claim, &effect, now)?;
        }
        tx.execute(update, params![id, now]).map_err(backend)?;
        tx.commit().map_err(backend)?;
        Ok(true)
    }

    /// Every claim made about a fact, oldest first, each with its own evidence. A fact
    /// from before revisions were kept has its current claim as the only one.
    pub fn re_fact_history(&self, fact_id: i64) -> Result<Vec<ReFactRevision>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, fact_id, value, status, evidence_id, run_id, applied, conflicts_with, created_at
                 FROM re_fact_revisions WHERE fact_id = ?1
                 UNION ALL
                 SELECT 0, id, value, status, evidence_id, run_id, 1, NULL, updated_at
                 FROM re_facts WHERE id = ?1
                   AND NOT EXISTS (SELECT 1 FROM re_fact_revisions WHERE fact_id = ?1)
                 ORDER BY 1",
            )
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![fact_id], revision_from_row)
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    fn re_touch_target(&self, hash: &str, run_id: &str) -> Result<(), MemoryError> {
        touch_target(&self.conn, hash, run_id, self.clock.now_ms())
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
    /// planner reading an executor's output, say) can read it by handle. The same result
    /// made again counts as new and points at its newest file.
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
                "INSERT INTO re_spills (handle, path, tool, target_hash, bytes, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(handle) DO UPDATE SET path = ?2, tool = ?3,
                   target_hash = COALESCE(?4, target_hash), created_at = ?6",
                params![
                    handle,
                    path,
                    tool,
                    target_hash,
                    bytes as i64,
                    self.clock.now_ms()
                ],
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

    /// What is known about a spilled result, by handle.
    pub fn re_spill(&self, handle: &str) -> Result<Option<ReSpill>, MemoryError> {
        self.conn
            .query_row(
                "SELECT handle, path, tool, target_hash, bytes FROM re_spills WHERE handle = ?1",
                params![handle],
                |row| {
                    Ok(ReSpill {
                        handle: row.get(0)?,
                        path: row.get(1)?,
                        tool: row.get(2)?,
                        target_hash: row.get(3)?,
                        bytes: row.get::<_, i64>(4)? as usize,
                    })
                },
            )
            .optional()
            .map_err(backend)
    }

    /// Large results kept about a target, newest first. One whose file is gone is left out.
    pub fn re_spills_for(
        &self,
        target_hash: &str,
        limit: usize,
    ) -> Result<Vec<ReSpill>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT handle, path, tool, target_hash, bytes FROM re_spills
                 WHERE target_hash = ?1 ORDER BY created_at DESC, rowid DESC",
            )
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![target_hash], |row| {
                Ok(ReSpill {
                    handle: row.get(0)?,
                    path: row.get(1)?,
                    tool: row.get(2)?,
                    target_hash: row.get(3)?,
                    bytes: row.get::<_, i64>(4)? as usize,
                })
            })
            .map_err(backend)?;
        rows.filter(|row| {
            row.as_ref()
                .map_or(true, |spill| std::path::Path::new(&spill.path).is_file())
        })
        .take(limit)
        .collect::<Result<_, _>>()
        .map_err(backend)
    }

    /// Records a fact, deduplicated by target, kind, and normalized key. A confirmed fact
    /// keeps its value against weaker claims, and a refutation always lands, except that
    /// refuting an earlier value leaves the confirmed one that replaced it. Only a
    /// confirmation with evidence the refutation had not seen reverses it. A second
    /// confirmed value becomes current and is marked as a conflict. Saying the current
    /// claim again clears its stale mark.
    pub fn re_note_fact(&self, fact: &NewFact<'_>) -> Result<(i64, FactOutcome), MemoryError> {
        let key = normalize_key(fact.key);
        if key.is_empty() {
            return Err(MemoryError::Backend("a fact needs a key".into()));
        }
        let value = clip(fact.value.trim(), RE_VALUE_CHARS);
        let claim = Claim {
            value: &value,
            status: fact.status,
            evidence_id: fact.evidence_id.map(str::trim).filter(|id| !id.is_empty()),
            run_id: fact.run_id,
        };
        let now = self.clock.now_ms();
        // Serialize the read/conditional write pair. A deferred transaction would let two
        // connections both read the confirmed row before one weakens it.
        let tx = immediate(&self.conn)?;
        if let Some(run) = fact.run_id {
            touch_target(&tx, fact.target_hash, run, now)?;
        }
        let existing = tx
            .query_row(
                &format!("SELECT {FACT_COLUMNS} FROM re_facts WHERE target_hash = ?1 AND kind = ?2 AND key = ?3"),
                params![fact.target_hash, fact.kind.as_str(), key],
                fact_from_row,
            )
            .optional()
            .map_err(backend)?;
        let (id, outcome) = match existing {
            None => {
                tx.execute(
                    "INSERT INTO re_facts (target_hash, kind, key, value, status, evidence_id, run_id, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                    params![
                        fact.target_hash,
                        fact.kind.as_str(),
                        key,
                        claim.value,
                        claim.status.as_str(),
                        claim.evidence_id,
                        claim.run_id,
                        now
                    ],
                )
                .map_err(backend)?;
                let id = tx.last_insert_rowid();
                let effect = Effect {
                    applied: true,
                    ..Effect::default()
                };
                add_revision(&tx, id, &claim, &effect, now)?;
                (id, FactOutcome::Inserted)
            }
            Some(current) => (current.id, revise_fact(&tx, &current, &claim, now)?),
        };
        if let Some(run) = fact.run_id {
            tx.execute(
                "INSERT OR IGNORE INTO re_fact_observations (fact_id, target_hash, run_id, at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![id, fact.target_hash, run, now],
            )
            .map_err(backend)?;
        }
        tx.commit().map_err(backend)?;
        Ok((id, outcome))
    }

    /// Facts about a target, strongest and newest first. `query` is matched by its words,
    /// so `player health` finds `player.health`: a fact needs more than half of them in its
    /// key, value, kind, or status, and those with more of them come first. Refuted facts
    /// come last, so they are seen but not mistaken for current ones.
    pub fn re_facts(
        &self,
        target_hash: &str,
        kind: Option<ReFactKind>,
        query: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ReFact>, MemoryError> {
        let query = query.map(FactQuery::new).filter(|query| !query.is_empty());
        // A query is matched below, so the limit has to wait for it.
        let rows_wanted = if query.is_some() { -1 } else { limit as i64 };
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {FACT_COLUMNS} FROM re_facts
                 WHERE target_hash = ?1
                   AND (?2 IS NULL OR kind = ?2)
                 ORDER BY CASE status WHEN 'confirmed' THEN 0 WHEN 'inferred' THEN 1 WHEN 'observed' THEN 2 ELSE 3 END,
                          updated_at DESC, id DESC
                 LIMIT ?3"
            ))
            .map_err(backend)?;
        let facts: Vec<ReFact> = stmt
            .query_map(
                params![target_hash, kind.map(|k| k.as_str()), rows_wanted],
                fact_from_row,
            )
            .map_err(backend)?
            .collect::<Result<_, _>>()
            .map_err(backend)?;
        let Some(query) = query else {
            return Ok(facts);
        };
        let mut found: Vec<(usize, ReFact)> = facts
            .into_iter()
            .filter_map(|fact| {
                let labels = [fact.kind.as_str(), fact.status.as_str()];
                let score = query.score(&fact.key, &fact.value, &labels);
                query
                    .is_mostly_covered(score)
                    .then_some((score.covered, fact))
            })
            .collect();
        // Stable, so facts that match equally well stay strongest and newest first.
        found.sort_by_key(|(covered, fact)| {
            (
                fact.status == ReStatus::Refuted,
                std::cmp::Reverse(*covered),
            )
        });
        Ok(found
            .into_iter()
            .take(limit)
            .map(|(_, fact)| fact)
            .collect())
    }

    /// Records a crash, or counts it again when its signature is known. A diagnosis
    /// already given is kept.
    pub fn re_record_crash(&self, crash: &NewCrash<'_>) -> Result<CrashRecord, MemoryError> {
        let key = crash.signature.key();
        let identity = crash_identity(&key, crash.target_hash);
        let now = self.clock.now_ms();
        let tx = immediate(&self.conn)?;
        tx.execute(
            "INSERT INTO re_crashes (signature, target_hash, identity_key, exception_code, exception_name, module, rva, dump_path, run_id, first_seen, last_seen)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)
             ON CONFLICT(identity_key) DO UPDATE SET count = count + 1, last_seen = ?10,
               dump_path = COALESCE(?8, dump_path), run_id = COALESCE(?9, run_id)",
            params![
                key,
                crash.target_hash,
                identity,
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
        let record = tx
            .query_row(
                &format!("SELECT {CRASH_COLUMNS} FROM re_crashes WHERE identity_key = ?1"),
                params![crash_identity(&key, crash.target_hash)],
                crash_from_row,
            )
            .map_err(backend)?;
        if let Some(run) = crash.run_id {
            tx.execute(
                "INSERT OR IGNORE INTO re_crash_observations (crash_id, target_hash, run_id, at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![record.id, crash.target_hash.unwrap_or(""), run, now],
            )
            .map_err(backend)?;
        }
        tx.commit().map_err(backend)?;
        Ok(record)
    }

    pub fn re_crash(&self, signature: &str) -> Result<Option<CrashRecord>, MemoryError> {
        self.conn
            .query_row(
                &format!("SELECT {CRASH_COLUMNS} FROM re_crashes WHERE signature = ?1 ORDER BY last_seen DESC, id DESC LIMIT 1"),
                params![signature],
                crash_from_row,
            )
            .optional()
            .map_err(backend)
    }

    /// A crash as seen on one build, or for `None` one whose build is not known.
    pub fn re_crash_for_target(
        &self,
        signature: &str,
        target_hash: Option<&str>,
    ) -> Result<Option<CrashRecord>, MemoryError> {
        self.conn
            .query_row(
                &format!("SELECT {CRASH_COLUMNS} FROM re_crashes WHERE identity_key = ?1"),
                params![crash_identity(signature, target_hash)],
                crash_from_row,
            )
            .optional()
            .map_err(backend)
    }

    /// Sets the root cause and fix status of a crash on one build. The same signature on
    /// another build is another crash and stays as it is. When the build has no such crash,
    /// one recorded without a known build is updated instead. Returns false when there is
    /// neither.
    pub fn re_set_crash_diagnosis(
        &self,
        signature: &str,
        target_hash: Option<&str>,
        root_cause: Option<&str>,
        fix_status: FixStatus,
    ) -> Result<bool, MemoryError> {
        let changed = self
            .conn
            .execute(
                "UPDATE re_crashes SET root_cause = COALESCE(?3, root_cause), fix_status = ?4
                 WHERE id = (SELECT id FROM re_crashes WHERE identity_key IN (?1, ?2)
                             ORDER BY identity_key = ?1 DESC LIMIT 1)",
                params![
                    crash_identity(signature, target_hash),
                    crash_identity(signature, None),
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

    /// How many facts are stored about a target, refuted and stale ones included.
    pub fn re_fact_count(&self, target_hash: &str) -> Result<usize, MemoryError> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM re_facts WHERE target_hash = ?1",
                params![target_hash],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count as usize)
            .map_err(backend)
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

    /// The binaries a run touched: the active one, then the most recently touched.
    fn re_run_targets(
        &self,
        run_id: &str,
        active: Option<&str>,
    ) -> Result<Vec<String>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT target_hash FROM re_target_runs WHERE run_id = ?1
                 ORDER BY target_hash IS ?2 DESC, at DESC, rowid DESC",
            )
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![run_id, active], |row| row.get(0))
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    /// The file name of a stored target, or nothing for an unknown one.
    fn re_target_name(&self, hash: &str) -> Result<String, MemoryError> {
        Ok(self
            .re_target(hash)?
            .map(|t| {
                t.path
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or(&t.path)
                    .to_string()
            })
            .unwrap_or_default())
    }

    /// Claims about a target that still stand, the run's own first, then strongest and
    /// newest. Refuted facts and those of a replaced version are left out.
    fn re_standing_facts(
        &self,
        target_hash: &str,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ReFact>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {FACT_COLUMNS} FROM re_facts
                 WHERE target_hash = ?1 AND status <> 'refuted' AND stale = 0
                 ORDER BY EXISTS (SELECT 1 FROM re_fact_observations o
                                  WHERE o.fact_id = re_facts.id AND o.run_id = ?2) DESC,
                          CASE status WHEN 'confirmed' THEN 0 WHEN 'inferred' THEN 1 ELSE 2 END,
                          updated_at DESC, id DESC
                 LIMIT ?3"
            ))
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![target_hash, run_id, limit as i64], fact_from_row)
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    /// Facts refuted on the binaries a run touched or its game's current ones, newest
    /// first, such as `offset player.speed (game.dll)`. The wrong value is not repeated.
    pub fn re_refuted_names(
        &self,
        run_id: &str,
        game_id: Option<&str>,
        max: usize,
    ) -> Result<Vec<String>, MemoryError> {
        let mut hashes = self.re_run_targets(run_id, None)?;
        if let Some(game) = game_id {
            for target in self.game_targets(game)? {
                if target.is_current && !hashes.contains(&target.target_hash) {
                    hashes.push(target.target_hash);
                }
            }
        }
        let mut stmt = self
            .conn
            .prepare(
                "SELECT updated_at, id, kind, key FROM re_facts
                 WHERE target_hash = ?1 AND status = 'refuted' AND stale = 0
                 ORDER BY updated_at DESC, id DESC LIMIT ?2",
            )
            .map_err(backend)?;
        let mut found: Vec<(i64, i64, String)> = Vec::new();
        for hash in &hashes {
            let name = self.re_target_name(hash)?;
            let rows = stmt
                .query_map(params![hash, max as i64], |row| {
                    let (kind, key): (String, String) = (row.get(2)?, row.get(3)?);
                    let text = format!("{kind} {} ({name})", clip(&key, 60));
                    Ok((row.get(0)?, row.get(1)?, text))
                })
                .map_err(backend)?;
            for row in rows {
                found.push(row.map_err(backend)?);
            }
        }
        found.sort_by(|a, b| b.cmp(a));
        Ok(found.into_iter().take(max).map(|(_, _, t)| t).collect())
    }

    /// Lines for the large results kept about the binaries a run touched, the active
    /// binary's first and then newest first, so they can be read back after a reset.
    pub fn re_handle_lines(
        &self,
        run_id: &str,
        active: Option<&str>,
        max: usize,
    ) -> Result<Vec<String>, MemoryError> {
        let mut lines = Vec::new();
        for hash in self.re_run_targets(run_id, active)? {
            if lines.len() >= max {
                break;
            }
            let name = self.re_target_name(&hash)?;
            for spill in self.re_spills_for(&hash, max - lines.len())? {
                lines.push(format!("{} ({name})", spill.line()));
            }
        }
        Ok(lines)
    }

    /// Short lines for what a run learned about the binaries it touched, for the brief
    /// after a compaction: the active binary first, then the most recently touched, each
    /// with the run's own findings first. A binary under investigation has its case before
    /// its findings. The next few binaries keep a line each, and one for their case, however
    /// much there is about the first. Empty for a run that did no reverse engineering, at
    /// the cost of one indexed query.
    pub fn re_digest(
        &self,
        run_id: &str,
        active: Option<&str>,
        max: usize,
    ) -> Result<Vec<ReDigestLine>, MemoryError> {
        let targets = self
            .re_run_targets(run_id, active)?
            .into_iter()
            .take(max)
            .map(|hash| Ok((self.re_active_case(&hash, Some(run_id))?, hash)))
            .collect::<Result<Vec<_>, MemoryError>>()?;
        let mut lines: Vec<ReDigestLine> = Vec::new();
        for (index, (case, hash)) in targets.iter().enumerate() {
            let left = max.saturating_sub(lines.len());
            if left == 0 {
                break;
            }
            let waiting: usize = targets[index + 1..]
                .iter()
                .take(DIGEST_OTHER_TARGETS)
                .map(|(case, _)| 1 + usize::from(case.is_some()))
                .sum();
            let short = &hash[..hash.len().min(12)];
            let name = self.re_target_name(hash)?;
            let job = match case {
                Some((case, _)) => self.re_unfinished_job(&case.case_id)?,
                None => None,
            };
            let case = case.as_ref().map(|(case, others)| {
                let target = if name.is_empty() { short } else { &name };
                let checkpoint = case.checkpoint(target, *others, job.as_ref());
                (&case.case_id, checkpoint)
            });
            // With one line left, the case says more than the target's totals.
            if case.is_none() || left > 1 {
                let summary = self.re_target_summary(hash)?;
                lines.push(ReDigestLine::Finding(format!(
                    "target {name} sha256:{short}: {} facts ({} confirmed), {} evidence ids, {} open crashes",
                    summary.facts, summary.confirmed, summary.evidence, summary.open_crashes
                )));
            }
            let held = lines.len() + usize::from(case.is_some());
            let room = max.saturating_sub(waiting).saturating_sub(held);
            let mut crashes = self.re_crashes(Some(hash), None, 3)?;
            crashes.truncate(room);
            let room = room - crashes.len();
            let mut facts = self.re_standing_facts(hash, run_id, room)?;
            let for_case = room - facts.len().min(room / 4);
            let mut of_case = Vec::new();
            if let Some((id, mut checkpoint)) = case {
                let held = checkpoint.details.len();
                if held > for_case {
                    checkpoint.details.truncate(for_case.saturating_sub(1));
                }
                let count = held - checkpoint.details.len();
                // Without a line to say so, the case's own line has the count.
                if count > 0 && for_case == 0 {
                    checkpoint.head.push_str(&format!(
                        ", {count} lines not shown (re_analysis_case show)"
                    ));
                }
                lines.push(ReDigestLine::Case {
                    text: format!("{}; {}", checkpoint.head, checkpoint.next),
                    short: checkpoint.short,
                });
                let details = checkpoint.details.into_iter();
                of_case.extend(details.map(|line| ReDigestLine::CaseDetail(format!("  {line}"))));
                if count > 0 && for_case > 0 {
                    of_case.push(ReDigestLine::CaseOmitted {
                        text: format!("  {count} more lines of {id}: re_analysis_case show"),
                        count,
                    });
                }
            }
            facts.truncate(room - of_case.len());
            lines.extend(of_case);
            let facts = facts.iter().map(ReFact::line);
            lines.extend(
                facts
                    .chain(crashes.iter().map(CrashRecord::line))
                    .map(|line| ReDigestLine::Finding(format!("  {line}"))),
            );
        }
        Ok(lines)
    }

    /// The text of [`Self::re_digest`].
    pub fn re_digest_lines(
        &self,
        run_id: &str,
        active: Option<&str>,
        max: usize,
    ) -> Result<Vec<String>, MemoryError> {
        Ok(self
            .re_digest(run_id, active, max)?
            .into_iter()
            .map(ReDigestLine::into_text)
            .collect())
    }
}
