//! A short lived, process wide cache of rendered game briefs.
//!
//! A run asks for the same brief several times: the planner and the executor at start,
//! and again after a resume. Each caller opens its own `TargetMemory`, so the cache is
//! shared by the process, and every hit is checked against the databases.
//!
//! The check is a random token in each database, renewed by triggers in the same
//! transaction as any write the brief can show, whichever connection or process makes it.
//! It is random rather than counted, so two files, or two histories of one file, never
//! share a token unless they hold the same data.
//!
//! The cache is only ever a shortcut. When a token cannot be read or its triggers cannot
//! be installed (a read-only file, a busy writer, an open transaction), the brief is
//! rendered as if there were no cache.

use crate::GameBrief;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How many briefs are kept. The least recently used one goes first.
const CAPACITY: usize = 32;

/// How long a brief is kept after it was rendered.
const TTL: Duration = Duration::from_secs(300);

/// How long installing the triggers may wait for another writer.
const INSTALL_WAIT_MS: i64 = 100;

/// A table the brief reads, and the columns that count when a row is updated. With none,
/// any update counts.
pub(crate) struct Watched {
    table: &'static str,
    columns: &'static [&'static str],
}

const fn all_of(table: &'static str) -> Watched {
    Watched {
        table,
        columns: &[],
    }
}

/// What the brief reads from `memory.db`. `evidence` and `links` are loaded with a record
/// but never reach the brief.
pub(crate) const MEMORY_TABLES: &[Watched] = &[
    all_of("games"),
    all_of("game_targets"),
    all_of("game_aliases"),
    all_of("re_facts"),
    // An open conflict is only in the revisions.
    all_of("re_fact_revisions"),
    all_of("re_crashes"),
    Watched {
        table: "records",
        columns: RECORD_COLUMNS,
    },
];

/// What the brief reads from `binary.db`.
pub(crate) const BINARY_TABLES: &[Watched] = &[
    all_of("facts"),
    all_of("fact_revisions"),
    all_of("fact_sources"),
    // Shared artifacts are shown as facts of the binary they fit.
    all_of("shared_artifacts"),
    all_of("shared_retractions"),
    Watched {
        table: "binaries",
        columns: &["path", "size", "arch"],
    },
];

/// Every column of `records` except `shown`, `misled`, and `last_used_at`. Showing a brief
/// updates those, which would otherwise throw away the brief that was just shown.
const RECORD_COLUMNS: &[&str] = &[
    "id",
    "kind",
    "source",
    "scope",
    "platforms",
    "fingerprint",
    "context",
    "error",
    "note",
    "attempted_fix",
    "outcome",
    "confidence",
    "confirmations",
    "contradictions",
    "helped",
    "status",
    "superseded_by",
    "created_at",
    "updated_at",
    "recency_at",
    "project_id",
    "topic",
    "slot",
    "why",
    "paths",
    "origin",
    "pinned",
    "ckey",
    "distinct_runs",
    "tokens",
    "check_kind",
    "check_arg",
    "game_id",
    "target_hash",
];

/// The content of one database, as far as the brief can tell.
pub(crate) type Generation = [u8; 16];

/// The generation of the database behind `conn`, installing its triggers the first time.
/// None when it cannot be known, which means the brief must not be cached.
pub(crate) fn generation(conn: &Connection, tables: &[Watched]) -> Option<Generation> {
    // Inside a transaction the token may describe writes that are rolled back later.
    if !conn.is_autocommit() {
        return None;
    }
    if let Some(found) = read(conn, tables) {
        return Some(found);
    }
    let wait: i64 = conn
        .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
        .ok()?;
    conn.pragma_update(None, "busy_timeout", wait.min(INSTALL_WAIT_MS))
        .ok()?;
    let installed = install(conn, tables);
    conn.pragma_update(None, "busy_timeout", wait).ok()?;
    installed.ok()?;
    read(conn, tables)
}

/// The token, unless a trigger is missing. A table that is rebuilt loses its triggers, and
/// writes after that would go unseen.
fn read(conn: &Connection, tables: &[Watched]) -> Option<Generation> {
    conn.query_row(
        "SELECT token FROM brief_generation WHERE id = 1 AND
           (SELECT count(*) FROM sqlite_master
             WHERE type = 'trigger' AND name GLOB 'brief_gen_v1_*') = ?1",
        params![(tables.len() * 3) as i64],
        |row| row.get(0),
    )
    .ok()
}

/// Creates the token and its triggers, replacing those of any other version. The token is
/// renewed, since writes may have gone unseen until now.
fn install(conn: &Connection, tables: &[Watched]) -> rusqlite::Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    // Another process may have done it while this one waited.
    if read(&tx, tables).is_some() {
        return Ok(());
    }
    let old: Vec<String> = tx
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'trigger' AND name GLOB 'brief_gen_*'",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for name in old {
        tx.execute_batch(&format!("DROP TRIGGER \"{name}\""))?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS brief_generation (
           id INTEGER PRIMARY KEY CHECK (id = 1), token BLOB NOT NULL
         );
         INSERT OR REPLACE INTO brief_generation (id, token) VALUES (1, randomblob(16));",
    )?;
    for Watched { table, columns } in tables {
        // The values are compared, since feedback writes `helped = helped + 0`.
        let changed = if columns.is_empty() {
            String::new()
        } else {
            let row = |of: &str| {
                let names: Vec<String> = columns.iter().map(|c| format!("{of}.{c}")).collect();
                names.join(", ")
            };
            format!("WHEN ({}) IS NOT ({})", row("OLD"), row("NEW"))
        };
        for (event, when) in [("INSERT", ""), ("UPDATE", changed.as_str()), ("DELETE", "")] {
            tx.execute_batch(&format!(
                "CREATE TRIGGER brief_gen_v1_{table}_{event} AFTER {event} ON {table} {when} BEGIN
                   UPDATE brief_generation SET token = randomblob(16) WHERE id = 1;
                 END"
            ))?;
        }
    }
    tx.commit()
}

/// Everything a brief depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BriefKey {
    pub memory: Generation,
    /// None when there is no `binary.db`.
    pub binary: Option<Generation>,
    pub game_id: String,
    pub target_hash: Option<String>,
    pub goal: Option<String>,
    pub mode: Option<String>,
    pub budget: usize,
}

struct Entry {
    key: BriefKey,
    brief: GameBrief,
    rendered: Instant,
}

/// Rendered briefs, least recently used first.
pub(crate) struct BriefCache(Mutex<Vec<Entry>>);

/// The cache every `TargetMemory` in this process shares.
pub(crate) static SHARED: BriefCache = BriefCache::new();

impl BriefCache {
    pub const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    pub fn get(&self, key: &BriefKey, now: Instant) -> Option<GameBrief> {
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| now.saturating_duration_since(entry.rendered) < TTL);
        let at = entries.iter().position(|entry| entry.key == *key)?;
        let entry = entries.remove(at);
        let brief = entry.brief.clone();
        entries.push(entry);
        Some(brief)
    }

    pub fn put(&self, key: BriefKey, brief: GameBrief, now: Instant) {
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.key != key);
        if entries.len() >= CAPACITY {
            entries.remove(0);
        }
        entries.push(Entry {
            key,
            brief,
            rendered: now,
        });
    }
}

#[cfg(test)]
mod tests;
