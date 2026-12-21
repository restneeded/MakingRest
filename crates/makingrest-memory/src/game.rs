//! Game profiles, target versions, and the unified target-memory read model.
//!
//! Cheat knowledge lives in two stores: `binary.db` (versioned structured facts written
//! by the workbench) and `re_*` tables in `memory.db` (reverse engineering evidence,
//! findings, and crashes). `TargetMemory` reads both behind one view and renders the
//! deterministic game brief a cheat run receives.

use crate::briefing::{estimate_tokens, render_compact_line};
use crate::re_evidence::{ReFact, ReTarget, ReTargetSeen};
use crate::sqlite::backend;
use crate::{
    MemoryError, MemoryRecord, PlatformTag, RecordId, RecordKind, RecordStatus, Scope, SqliteStore,
    Topic, normalize_key,
};
use makingrest_bindb::BinaryDb;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Token cap of the game brief injected at run start or on target detection.
pub const GAME_BRIEF_TOKENS: usize = 500;

/// Target kinds that represent a runnable program and may create a game profile.
pub const EXECUTABLE_KINDS: &[&str] = &[
    "pe",
    "dotnet_assembly",
    "elf",
    "macho",
    "android_package",
    "javascript",
    "asar",
    "web",
];

/// A game profile the user and the runtime build up from probed targets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameProfile {
    pub id: String,
    pub name: String,
    pub exe_name: String,
    pub engine: Option<String>,
    pub anti_cheat: Option<String>,
    pub preferred_mode: Option<String>,
    pub notes: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Editable profile fields, sent from the Memory tab.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamePatch {
    pub name: Option<String>,
    pub exe_name: Option<String>,
    pub engine: Option<String>,
    pub anti_cheat: Option<String>,
    pub preferred_mode: Option<String>,
    pub notes: Option<String>,
}

/// One binary version linked to a game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameTarget {
    pub game_id: String,
    pub target_hash: String,
    pub exe_path: String,
    pub arch: Option<String>,
    pub size: u64,
    pub version_label: Option<String>,
    pub is_current: bool,
    pub first_seen: i64,
    pub last_seen: i64,
}

/// Summary row for the game list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GameSummary {
    pub id: String,
    pub name: String,
    pub exe_name: String,
    pub engine: Option<String>,
    pub anti_cheat: Option<String>,
    pub preferred_mode: Option<String>,
    pub notes: Option<String>,
    pub current_hash: Option<String>,
    pub current_version: Option<String>,
    pub targets: usize,
    pub facts: usize,
    pub offsets: usize,
    pub signatures: usize,
    pub crashes: usize,
    pub open_crashes: usize,
    pub recipes: usize,
    pub stale_facts: usize,
    pub lessons: usize,
    pub stale: bool,
    pub last_seen: Option<i64>,
    pub last_run_ms: Option<i64>,
}

/// One fact about a target, from either store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TargetFact {
    /// `re` or `db`.
    pub source: String,
    pub id: i64,
    pub source_id: String,
    pub game_id: Option<String>,
    pub target_hash: String,
    pub kind: String,
    pub key: String,
    pub value: String,
    pub status: String,
    pub confidence: Option<String>,
    pub evidence: Option<String>,
    pub run_id: Option<String>,
    pub tool: Option<String>,
    pub updated_at: i64,
    pub stale: bool,
    pub stale_reason: Option<String>,
    /// Another source has a stronger claim for the same kind and key.
    pub outranked: bool,
    /// Sources disagree about this fact's value.
    pub conflict: bool,
    pub is_current: bool,
}

/// One crash linked to a game target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TargetCrash {
    pub id: i64,
    pub game_id: Option<String>,
    pub signature: String,
    pub target_hash: Option<String>,
    pub exception_code: u32,
    pub exception_name: String,
    pub module: String,
    pub rva: u64,
    pub root_cause: Option<String>,
    pub fix_status: String,
    pub dump_path: Option<String>,
    pub count: u32,
    pub run_id: Option<String>,
    pub first_seen: i64,
    pub last_seen: i64,
}

/// One recipe slot held by a game-scoped record.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecipeSlot {
    pub slot: String,
    pub record_id: u64,
    pub action: String,
    pub context: String,
    pub confidence: f32,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct GameRecipe {
    pub build: Option<RecipeSlot>,
    pub launch: Option<RecipeSlot>,
    pub verify: Option<RecipeSlot>,
    pub menu: Option<RecipeSlot>,
    pub mode: Option<String>,
    pub target_hash: Option<String>,
}

/// Everything the Memory tab and CLI show for one game.
#[derive(Debug, Clone, PartialEq)]
pub struct GameDetail {
    pub profile: GameProfile,
    pub targets: Vec<GameTarget>,
    pub facts: Vec<TargetFact>,
    pub crashes: Vec<TargetCrash>,
    pub recipe: GameRecipe,
    pub records: Vec<MemoryRecord>,
    pub brief: GameBrief,
    pub stale_facts: usize,
    pub stale_targets: usize,
}

/// A rendered game brief with its budget and what was left out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameBrief {
    pub game_id: String,
    pub game: String,
    pub target_hash: Option<String>,
    pub text: String,
    pub tokens: usize,
    pub limit: usize,
    pub facts_included: usize,
    pub facts_omitted: usize,
    pub crashes_included: usize,
    pub crashes_omitted: usize,
    pub records_included: usize,
    pub records_omitted: usize,
    pub stale_included: usize,
    pub record_ids: Vec<u64>,
}

/// What linking a probed target to a game changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TargetLink {
    pub game_id: Option<String>,
    pub game_name: Option<String>,
    pub created_game: bool,
    pub new_version: bool,
    pub previous_hash: Option<String>,
    pub stale_facts: usize,
}

/// A target stored in either database that is not linked to a game yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnlinkedTarget {
    pub hash: String,
    pub path: String,
    pub kind: String,
    pub arch: Option<String>,
    pub size: u64,
    pub source: String,
    pub facts: usize,
    pub last_seen: i64,
}

fn db_err(e: impl std::fmt::Display) -> MemoryError {
    MemoryError::Backend(e.to_string())
}

/// Converts a stored RE fact into the unified fact row.
pub fn target_fact_from_re(fact: &ReFact, game_id: Option<String>, is_current: bool) -> TargetFact {
    TargetFact {
        source: "re".into(),
        id: fact.id,
        source_id: format!("re:{}", fact.id),
        game_id,
        target_hash: fact.target_hash.clone(),
        kind: fact.kind.as_str().to_string(),
        key: fact.key.clone(),
        value: fact.value.clone(),
        status: fact.status.as_str().to_string(),
        confidence: None,
        evidence: fact.evidence_id.clone(),
        run_id: fact.run_id.clone(),
        tool: None,
        updated_at: fact.updated_at,
        stale: fact.stale,
        stale_reason: fact.stale_reason.clone(),
        outranked: false,
        conflict: false,
        is_current,
    }
}

/// Converts a stored binary.db fact into the unified fact row.
pub fn target_fact_from_db(
    fact: &makingrest_bindb::FactRecord,
    game_id: Option<String>,
    is_current: bool,
) -> TargetFact {
    let status = serde_json::to_value(fact.status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "inferred".into());
    let confidence = serde_json::to_value(fact.confidence)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string));
    let value = match &fact.value {
        serde_json::Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    };
    let source = fact.sources.last();
    TargetFact {
        source: "db".into(),
        id: fact.id,
        source_id: format!("db:{}", fact.id),
        game_id,
        target_hash: fact.binary_id.clone(),
        kind: fact.kind.to_ascii_lowercase(),
        key: fact.key.clone(),
        value,
        status,
        confidence,
        evidence: source.and_then(|s| s.evidence.clone()),
        run_id: fact.sources.iter().rev().find_map(|s| s.run_id.clone()),
        tool: source.map(|s| s.tool.clone()),
        updated_at: fact.updated_at as i64,
        stale: fact.stale,
        stale_reason: fact.stale_reason.clone(),
        outranked: false,
        conflict: false,
        is_current,
    }
}

fn normalized_path(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

pub fn exe_name_of(path: &str) -> String {
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or(path)
        .trim()
        .to_string()
}

fn stem_of(exe_name: &str) -> String {
    match exe_name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => exe_name.to_string(),
    }
}

fn slugify(text: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() { "game".into() } else { out }
}

fn game_name_from_exe(exe_name: &str) -> String {
    let stem = stem_of(exe_name);
    let stem = stem.trim();
    if stem.is_empty() {
        "Game".into()
    } else {
        stem.to_string()
    }
}

pub fn is_executable_kind(kind: &str) -> bool {
    EXECUTABLE_KINDS.contains(&kind.to_ascii_lowercase().as_str())
}

fn clip_chars(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut out: String = flat.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn rank_status(status: &str) -> u8 {
    match status.to_ascii_lowercase().as_str() {
        "confirmed" => 0,
        "observed" => 1,
        "inferred" | "low" | "medium" | "high" => 2,
        "refuted" => 3,
        _ => 2,
    }
}

fn kind_order(kind: &str) -> u8 {
    match kind.to_ascii_lowercase().as_str() {
        "offset" => 0,
        "field" => 1,
        "binding" => 2,
        "signature" => 3,
        "struct" => 4,
        "symbol" => 5,
        "engine" => 6,
        "finding" => 7,
        "note" => 8,
        _ => 9,
    }
}

fn is_structured_kind(kind: &str) -> bool {
    matches!(
        kind.to_ascii_lowercase().as_str(),
        "offset" | "field" | "binding" | "signature" | "struct" | "symbol"
    )
}

fn unique_game_id(conn: &Connection, base: &str) -> Result<String, MemoryError> {
    let base = slugify(base);
    let mut candidate = base.clone();
    let mut n = 2;
    loop {
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM games WHERE id = ?1",
                params![candidate],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)?;
        if exists.is_none() {
            return Ok(candidate);
        }
        candidate = format!("{base}-{n}");
        n += 1;
    }
}

fn insert_game(
    conn: &Connection,
    id: &str,
    name: &str,
    exe_name: &str,
    created_at: i64,
    updated_at: i64,
) -> Result<(), MemoryError> {
    conn.execute(
        "INSERT INTO games (id, name, exe_name, engine, anti_cheat, preferred_mode, notes, created_at, updated_at)
         VALUES (?1, ?2, ?3, NULL, NULL, NULL, NULL, ?4, ?5)",
        params![id, name, exe_name, created_at, updated_at],
    )
    .map_err(backend)?;
    Ok(())
}

/// Backfills games and target links from `re_targets` during the v3 to v4 migration.
/// Groups by normalized executable path first and by a unique executable file name
/// second; non-executable probes stay unlinked.
pub(crate) fn backfill_games(conn: &Connection) -> Result<(), MemoryError> {
    let mut stmt = conn
        .prepare(
            "SELECT hash, path, kind, arch, size, first_seen, last_seen FROM re_targets ORDER BY last_seen, hash",
        )
        .map_err(backend)?;
    let rows = stmt
        .query_map(params![], |row| {
            Ok((
                ReTarget {
                    hash: row.get(0)?,
                    path: row.get(1)?,
                    kind: row.get(2)?,
                    arch: row.get(3)?,
                    size: row.get::<_, i64>(4)? as u64,
                },
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })
        .map_err(backend)?;
    let targets: Vec<(ReTarget, i64, i64)> =
        rows.collect::<Result<Vec<_>, _>>().map_err(backend)?;

    // Existing game targets, by normalized path.
    let mut path_game: BTreeMap<String, String> = BTreeMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT game_id, exe_path FROM game_targets")
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(backend)?;
        for row in rows {
            let (game, path) = row.map_err(backend)?;
            path_game.insert(normalized_path(&path), game);
        }
    }

    let mut game_first_last: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    let mut game_targets: BTreeMap<String, Vec<(String, i64, i64)>> = BTreeMap::new();

    for (target, first_seen, last_seen) in &targets {
        if !is_executable_kind(&target.kind) {
            continue;
        }
        let exe_name = exe_name_of(&target.path);
        let norm = normalized_path(&target.path);
        let game_id = if let Some(id) = path_game.get(&norm) {
            id.clone()
        } else if let Some(id) = unique_exe_game(conn, &exe_name)? {
            path_game.insert(norm.clone(), id.clone());
            id
        } else {
            let stem = game_name_from_exe(&exe_name);
            let id = unique_game_id(conn, &stem)?;
            insert_game(conn, &id, &stem, &exe_name, *first_seen, *last_seen)?;
            path_game.insert(norm.clone(), id.clone());
            id
        };
        let entry = game_first_last
            .entry(game_id.clone())
            .or_insert((*first_seen, *last_seen));
        entry.0 = entry.0.min(*first_seen);
        entry.1 = entry.1.max(*last_seen);
        game_targets.entry(game_id.clone()).or_default().push((
            target.hash.clone(),
            *first_seen,
            *last_seen,
        ));
        conn.execute(
            "INSERT OR IGNORE INTO game_targets (game_id, target_hash, exe_path, arch, size, version_label, is_current, first_seen, last_seen)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, 0, ?6, ?7)",
            params![
                game_id,
                target.hash,
                target.path,
                target.arch,
                target.size as i64,
                *first_seen,
                *last_seen
            ],
        )
        .map_err(backend)?;
    }

    for (game_id, hashes) in &game_targets {
        let mut sorted = hashes.clone();
        sorted.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
        let Some((current_hash, _, _)) = sorted.first() else {
            continue;
        };
        for (hash, _, _) in &sorted {
            let is_current = if hash == current_hash { 1 } else { 0 };
            conn.execute(
                "UPDATE game_targets SET is_current = ?1 WHERE game_id = ?2 AND target_hash = ?3",
                params![is_current, game_id, hash],
            )
            .map_err(backend)?;
        }
        let short = &current_hash[..current_hash.len().min(12)];
        for (hash, _, _) in sorted.iter().skip(1) {
            let reason = format!("newer version {short} is current");
            conn.execute(
                "UPDATE re_facts SET stale = 1, stale_reason = ?2 WHERE target_hash = ?1 AND stale = 0",
                params![hash, reason],
            )
            .map_err(backend)?;
        }
        if let Some((_, last_seen)) = game_first_last.get(game_id) {
            conn.execute(
                "UPDATE games SET updated_at = ?2 WHERE id = ?1",
                params![game_id, last_seen],
            )
            .map_err(backend)?;
        }
    }
    Ok(())
}

fn unique_exe_game(conn: &Connection, exe_name: &str) -> Result<Option<String>, MemoryError> {
    let want = exe_name.to_ascii_lowercase();
    let mut stmt = conn
        .prepare("SELECT id, exe_name FROM games ORDER BY id")
        .map_err(backend)?;
    let rows = stmt
        .query_map(params![], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(backend)?;
    let mut found = Vec::new();
    for row in rows {
        let (id, name) = row.map_err(backend)?;
        if name.to_ascii_lowercase() == want {
            found.push(id);
        }
    }
    Ok(if found.len() == 1 { found.pop() } else { None })
}

fn path_game(conn: &Connection, path: &str) -> Result<Option<String>, MemoryError> {
    let want = normalized_path(path);
    let mut stmt = conn
        .prepare("SELECT game_id, exe_path FROM game_targets")
        .map_err(backend)?;
    let rows = stmt
        .query_map(params![], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(backend)?;
    for row in rows {
        let (game, seen) = row.map_err(backend)?;
        if normalized_path(&seen) == want {
            return Ok(Some(game));
        }
    }
    Ok(None)
}

fn profile_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GameProfile> {
    Ok(GameProfile {
        id: row.get(0)?,
        name: row.get(1)?,
        exe_name: row.get(2)?,
        engine: row.get(3)?,
        anti_cheat: row.get(4)?,
        preferred_mode: row.get(5)?,
        notes: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

const PROFILE_COLUMNS: &str =
    "id, name, exe_name, engine, anti_cheat, preferred_mode, notes, created_at, updated_at";

fn target_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GameTarget> {
    Ok(GameTarget {
        game_id: row.get(0)?,
        target_hash: row.get(1)?,
        exe_path: row.get(2)?,
        arch: row.get(3)?,
        size: row.get::<_, i64>(4)? as u64,
        version_label: row.get(5)?,
        is_current: row.get::<_, i64>(6)? != 0,
        first_seen: row.get(7)?,
        last_seen: row.get(8)?,
    })
}

const TARGET_COLUMNS: &str =
    "game_id, target_hash, exe_path, arch, size, version_label, is_current, first_seen, last_seen";

impl SqliteStore {
    /// One game profile by id.
    pub fn game_profile(&self, id: &str) -> Result<Option<GameProfile>, MemoryError> {
        self.conn
            .query_row(
                &format!("SELECT {PROFILE_COLUMNS} FROM games WHERE id = ?1"),
                params![id],
                profile_from_row,
            )
            .optional()
            .map_err(backend)
    }

    /// Every game profile, by name.
    pub fn games(&self) -> Result<Vec<GameProfile>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {PROFILE_COLUMNS} FROM games ORDER BY lower(name), id"
            ))
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![], profile_from_row)
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    /// The game that holds a target hash, if any.
    pub fn game_for_target(&self, hash: &str) -> Result<Option<GameProfile>, MemoryError> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {PROFILE_COLUMNS} FROM games WHERE id = (SELECT game_id FROM game_targets WHERE target_hash = ?1 LIMIT 1)"
                ),
                params![hash],
                profile_from_row,
            )
            .optional()
            .map_err(backend)
    }

    /// Find a game by id, name (case-insensitive), or target hash prefix.
    pub fn find_game(&self, query: &str) -> Result<Option<GameProfile>, MemoryError> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(None);
        }
        if let Some(found) = self.game_profile(q)? {
            return Ok(Some(found));
        }
        let lower = q.to_ascii_lowercase();
        for game in self.games()? {
            if game.name.to_ascii_lowercase() == lower
                || game.exe_name.to_ascii_lowercase() == lower
            {
                return Ok(Some(game));
            }
        }
        self.conn
            .query_row(
                &format!(
                    "SELECT {PROFILE_COLUMNS} FROM games WHERE id = (SELECT game_id FROM game_targets WHERE target_hash LIKE ?1 || '%' ORDER BY last_seen DESC LIMIT 1)"
                ),
                params![q],
                profile_from_row,
            )
            .optional()
            .map_err(backend)
    }

    /// The target versions of one game, newest current target first.
    pub fn game_targets(&self, game_id: &str) -> Result<Vec<GameTarget>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {TARGET_COLUMNS} FROM game_targets WHERE game_id = ?1 ORDER BY is_current DESC, last_seen DESC, target_hash"
            ))
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![game_id], target_from_row)
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    /// The current target of a game, if one is marked current.
    pub fn game_current_target(&self, game_id: &str) -> Result<Option<GameTarget>, MemoryError> {
        Ok(self
            .game_targets(game_id)?
            .into_iter()
            .find(|t| t.is_current))
    }

    /// Updates editable profile fields from a patch. Empty strings clear optional ones
    /// except the name and executable name.
    pub fn game_update(&mut self, id: &str, patch: &GamePatch) -> Result<GameProfile, MemoryError> {
        let mut game = self
            .game_profile(id)?
            .ok_or_else(|| MemoryError::Backend(format!("no game has the id `{id}`")))?;
        if let Some(name) = &patch.name {
            let name = name.trim();
            if !name.is_empty() {
                game.name = name.to_string();
            }
        }
        if let Some(exe) = &patch.exe_name {
            game.exe_name = exe.trim().to_string();
        }
        let clean = |value: &Option<String>| -> Option<String> {
            value
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        if patch.engine.is_some() {
            game.engine = clean(&patch.engine);
        }
        if patch.anti_cheat.is_some() {
            game.anti_cheat = clean(&patch.anti_cheat);
        }
        if patch.preferred_mode.is_some() {
            game.preferred_mode = clean(&patch.preferred_mode);
        }
        if patch.notes.is_some() {
            game.notes = clean(&patch.notes);
        }
        let now = self.clock.now_ms();
        self.conn
            .execute(
                "UPDATE games SET name = ?2, exe_name = ?3, engine = ?4, anti_cheat = ?5, preferred_mode = ?6, notes = ?7, updated_at = ?8 WHERE id = ?1",
                params![
                    id,
                    game.name,
                    game.exe_name,
                    game.engine,
                    game.anti_cheat,
                    game.preferred_mode,
                    game.notes,
                    now
                ],
            )
            .map_err(backend)?;
        game.updated_at = now;
        Ok(game)
    }

    /// Merges `other` into `keep`: target links, game-scoped records, and candidates move
    /// over, and `other` is removed. Returns the updated keep profile.
    pub fn game_merge(&mut self, keep: &str, other: &str) -> Result<GameProfile, MemoryError> {
        if keep == other {
            return Err(MemoryError::Backend(
                "a game cannot be merged with itself".into(),
            ));
        }
        let keep_game = self
            .game_profile(keep)?
            .ok_or_else(|| MemoryError::Backend(format!("no game has the id `{keep}`")))?;
        let other_game = self
            .game_profile(other)?
            .ok_or_else(|| MemoryError::Backend(format!("no game has the id `{other}`")))?;
        let now = self.clock.now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "INSERT OR IGNORE INTO game_targets (game_id, target_hash, exe_path, arch, size, version_label, is_current, first_seen, last_seen)
             SELECT ?1, target_hash, exe_path, arch, size, version_label, is_current, first_seen, last_seen FROM game_targets WHERE game_id = ?2",
            params![keep, other],
        )
        .map_err(backend)?;
        tx.execute(
            "DELETE FROM game_targets WHERE game_id = ?1",
            params![other],
        )
        .map_err(backend)?;
        let other_scope = format!("game:{other}");
        let keep_scope = format!("game:{keep}");
        tx.execute(
            "UPDATE records SET scope = ?1, game_id = ?2, updated_at = ?3 WHERE scope = ?4 OR game_id = ?5",
            params![keep_scope, keep, now, other_scope, other],
        )
        .map_err(backend)?;
        tx.execute(
            "UPDATE candidates SET game_id = ?1 WHERE game_id = ?2",
            params![keep, other],
        )
        .map_err(backend)?;
        tx.execute(
            "UPDATE games SET engine = COALESCE(engine, ?2), anti_cheat = COALESCE(anti_cheat, ?3), preferred_mode = COALESCE(preferred_mode, ?4), notes = COALESCE(notes, ?5), updated_at = ?6 WHERE id = ?1",
            params![
                keep,
                other_game.engine,
                other_game.anti_cheat,
                other_game.preferred_mode,
                other_game.notes,
                now
            ],
        )
        .map_err(backend)?;
        tx.execute("DELETE FROM games WHERE id = ?1", params![other])
            .map_err(backend)?;
        tx.commit().map_err(backend)?;
        self.refresh_game_current(keep)?;
        let mut game = keep_game;
        game.updated_at = now;
        self.game_profile(keep)?
            .ok_or_else(|| MemoryError::Backend("the kept game vanished".into()))
    }

    /// Recomputes which target of a game is current (newest `last_seen`) and marks other
    /// targets' facts stale.
    fn refresh_game_current(&self, game_id: &str) -> Result<(), MemoryError> {
        let targets = self.game_targets(game_id)?;
        if targets.is_empty() {
            return Ok(());
        }
        let current = targets
            .iter()
            .max_by(|a, b| {
                a.last_seen
                    .cmp(&b.last_seen)
                    .then(b.target_hash.cmp(&a.target_hash))
            })
            .map(|t| t.target_hash.clone());
        let Some(current) = current else {
            return Ok(());
        };
        let short = &current[..current.len().min(12)];
        for target in &targets {
            let is_current = if target.target_hash == current { 1 } else { 0 };
            self.conn
                .execute(
                    "UPDATE game_targets SET is_current = ?1 WHERE game_id = ?2 AND target_hash = ?3",
                    params![is_current, game_id, target.target_hash],
                )
                .map_err(backend)?;
            if is_current == 0 {
                let reason = format!("newer version {short} is current");
                self.conn
                    .execute(
                        "UPDATE re_facts SET stale = 1, stale_reason = ?2 WHERE target_hash = ?1 AND stale = 0",
                        params![target.target_hash, reason],
                    )
                    .map_err(backend)?;
            } else {
                self.conn
                    .execute(
                        "UPDATE re_facts SET stale = 0, stale_reason = NULL WHERE target_hash = ?1 AND stale_reason LIKE 'newer version%'",
                        params![target.target_hash],
                    )
                    .map_err(backend)?;
            }
        }
        Ok(())
    }

    /// Links a probed target to a game, creating the game when needed. A new hash becomes
    /// the current version and marks older target facts stale.
    pub fn link_target_to_game(&self, target: &ReTarget) -> Result<TargetLink, MemoryError> {
        if !is_executable_kind(&target.kind) {
            return Ok(TargetLink::default());
        }
        let now = self.clock.now_ms();
        let exe_name = exe_name_of(&target.path);
        let (game_id, game_name, created_game) =
            if let Some(id) = path_game(&self.conn, &target.path)? {
                let name = self
                    .game_profile(&id)?
                    .map(|g| g.name)
                    .unwrap_or_else(|| game_name_from_exe(&exe_name));
                (id, name, false)
            } else if let Some(id) = unique_exe_game(&self.conn, &exe_name)? {
                let name = self
                    .game_profile(&id)?
                    .map(|g| g.name)
                    .unwrap_or_else(|| game_name_from_exe(&exe_name));
                (id, name, false)
            } else {
                let name = game_name_from_exe(&exe_name);
                let id = unique_game_id(&self.conn, &name)?;
                insert_game(&self.conn, &id, &name, &exe_name, now, now)?;
                (id, name, true)
            };

        let existing: Option<i64> = self
            .conn
            .query_row(
                "SELECT is_current FROM game_targets WHERE game_id = ?1 AND target_hash = ?2",
                params![game_id, target.hash],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)?;
        let previous: Option<String> = self
            .conn
            .query_row(
                "SELECT target_hash FROM game_targets WHERE game_id = ?1 AND is_current = 1 ORDER BY last_seen DESC LIMIT 1",
                params![game_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)?;

        let mut new_version = false;
        let mut stale_facts = 0;
        let previous_hash = if previous.as_deref() != Some(target.hash.as_str()) {
            previous.clone()
        } else {
            None
        };

        if let Some(is_current) = existing {
            if is_current == 1 {
                self.conn
                    .execute(
                        "UPDATE game_targets SET exe_path = ?3, arch = ?4, size = ?5, last_seen = ?6 WHERE game_id = ?1 AND target_hash = ?2",
                        params![
                            game_id,
                            target.hash,
                            target.path,
                            target.arch,
                            target.size as i64,
                            now
                        ],
                    )
                    .map_err(backend)?;
            } else {
                new_version = previous.is_some();
                self.conn
                    .execute(
                        "UPDATE game_targets SET is_current = 0 WHERE game_id = ?1",
                        params![game_id],
                    )
                    .map_err(backend)?;
                self.conn
                    .execute(
                        "UPDATE game_targets SET is_current = 1, exe_path = ?3, arch = ?4, size = ?5, last_seen = ?6 WHERE game_id = ?1 AND target_hash = ?2",
                        params![
                            game_id,
                            target.hash,
                            target.path,
                            target.arch,
                            target.size as i64,
                            now
                        ],
                    )
                    .map_err(backend)?;
            }
        } else {
            new_version = previous.is_some();
            if previous.is_some() {
                self.conn
                    .execute(
                        "UPDATE game_targets SET is_current = 0 WHERE game_id = ?1",
                        params![game_id],
                    )
                    .map_err(backend)?;
            }
            self.conn
                .execute(
                    "INSERT INTO game_targets (game_id, target_hash, exe_path, arch, size, version_label, is_current, first_seen, last_seen)
                     VALUES (?1, ?2, ?3, ?4, ?5, NULL, 1, ?6, ?6)",
                    params![
                        game_id,
                        target.hash,
                        target.path,
                        target.arch,
                        target.size as i64,
                        now
                    ],
                )
                .map_err(backend)?;
        }

        if let Some(old) = &previous_hash {
            let short = &target.hash[..target.hash.len().min(12)];
            let reason = format!("newer version {short} is current");
            stale_facts = self.re_mark_target_facts_stale(old, &reason)?;
        }
        self.conn
            .execute(
                "UPDATE re_facts SET stale = 0, stale_reason = NULL WHERE target_hash = ?1 AND stale_reason LIKE 'newer version%'",
                params![target.hash],
            )
            .map_err(backend)?;
        self.conn
            .execute(
                "UPDATE games SET updated_at = ?2 WHERE id = ?1",
                params![game_id, now],
            )
            .map_err(backend)?;
        Ok(TargetLink {
            game_id: Some(game_id),
            game_name: Some(game_name),
            created_game,
            new_version,
            previous_hash,
            stale_facts,
        })
    }

    /// Assigns a target to an existing game or a new one named from `game_ref`.
    pub fn game_assign_target(
        &mut self,
        hash: &str,
        game_ref: &str,
        fallback: Option<&ReTarget>,
    ) -> Result<GameProfile, MemoryError> {
        let game_ref = game_ref.trim();
        if game_ref.is_empty() {
            return Err(MemoryError::Backend(
                "choose a game to assign the target to".into(),
            ));
        }
        let target = if let Some(t) = self.re_target(hash)? {
            t
        } else if let Some(t) = fallback {
            t.clone()
        } else {
            return Err(MemoryError::Backend(format!(
                "no target with the hash `{hash}` was found"
            )));
        };
        let profile = if let Some(found) = self.find_game(game_ref)? {
            found
        } else {
            let now = self.clock.now_ms();
            let exe_name = exe_name_of(&target.path);
            let name = game_ref.to_string();
            let id = unique_game_id(&self.conn, &name)?;
            insert_game(&self.conn, &id, &name, &exe_name, now, now)?;
            self.game_profile(&id)?
                .ok_or_else(|| MemoryError::Backend("the new game was not stored".into()))?
        };
        let now = self.clock.now_ms();
        let previous: Option<String> = self
            .conn
            .query_row(
                "SELECT target_hash FROM game_targets WHERE game_id = ?1 AND is_current = 1 LIMIT 1",
                params![profile.id],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)?;
        let is_current = previous.as_deref().is_none_or(|p| p == hash);
        if is_current && previous.as_deref() != Some(hash) {
            self.conn
                .execute(
                    "UPDATE game_targets SET is_current = 0 WHERE game_id = ?1",
                    params![profile.id],
                )
                .map_err(backend)?;
        }
        self.conn
            .execute(
                "INSERT INTO game_targets (game_id, target_hash, exe_path, arch, size, version_label, is_current, first_seen, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?7)
                 ON CONFLICT(game_id, target_hash) DO UPDATE SET
                   exe_path = CASE WHEN excluded.exe_path <> '' THEN excluded.exe_path ELSE game_targets.exe_path END,
                   arch = COALESCE(excluded.arch, game_targets.arch),
                   size = CASE WHEN excluded.size <> 0 THEN excluded.size ELSE game_targets.size END,
                   is_current = MAX(game_targets.is_current, excluded.is_current),
                   last_seen = MAX(game_targets.last_seen, excluded.last_seen)",
                params![
                    profile.id,
                    hash,
                    target.path,
                    target.arch,
                    target.size as i64,
                    is_current as i64,
                    now
                ],
            )
            .map_err(backend)?;
        if is_current
            && let Some(old) = &previous
            && old != hash
        {
            let short = &hash[..hash.len().min(12)];
            self.re_mark_target_facts_stale(old, &format!("newer version {short} is current"))?;
        }
        self.conn
            .execute(
                "UPDATE games SET updated_at = ?2 WHERE id = ?1",
                params![profile.id, now],
            )
            .map_err(backend)?;
        self.game_profile(&profile.id)?
            .ok_or_else(|| MemoryError::Backend("the game vanished".into()))
    }

    /// Links a record to the active game and target without changing its scope.
    pub fn link_record_game(
        &self,
        id: RecordId,
        game_id: Option<&str>,
        target_hash: Option<&str>,
    ) -> Result<(), MemoryError> {
        if game_id.is_none() && target_hash.is_none() {
            return Ok(());
        }
        self.conn
            .execute(
                "UPDATE records SET game_id = COALESCE(?2, game_id), target_hash = COALESCE(?3, target_hash) WHERE id = ?1",
                params![id.0 as i64, game_id, target_hash],
            )
            .map_err(backend)?;
        Ok(())
    }

    /// Links every record written or confirmed in a run to the run's game and target.
    pub fn link_run_records_to_game(
        &self,
        run_id: &str,
        game_id: &str,
        target_hash: Option<&str>,
    ) -> Result<usize, MemoryError> {
        let changed = self
            .conn
            .execute(
                "UPDATE records SET game_id = COALESCE(game_id, ?2), target_hash = COALESCE(target_hash, ?3) WHERE id IN (SELECT record_id FROM evidence WHERE kind = 'run' AND value = ?1) AND scope != 'global'",
                params![run_id, game_id, target_hash],
            )
            .map_err(backend)?;
        Ok(changed)
    }

    /// Active and flagged records scoped to a game, newest first.
    pub fn records_for_game(
        &self,
        game_id: &str,
        include_inactive: bool,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        let scope = format!("game:{game_id}");
        let sql = if include_inactive {
            "SELECT id FROM records WHERE (scope = ?1 OR game_id = ?2) ORDER BY id DESC"
        } else {
            "SELECT id FROM records WHERE (scope = ?1 OR game_id = ?2) AND status IN ('active', 'flagged') ORDER BY id DESC"
        };
        let ids = self.ids(sql, params![scope, game_id])?;
        self.get_all(ids)
    }
}

/// The unified read model over `memory.db` target tables and `binary.db`.
pub struct TargetMemory<'a> {
    store: &'a SqliteStore,
    db: Option<BinaryDb>,
    db_path: Option<PathBuf>,
}

impl<'a> TargetMemory<'a> {
    /// Opens the read model. A missing `binary.db` is normal and yields an empty source.
    pub fn new(store: &'a SqliteStore, binary_db_path: Option<&Path>) -> Self {
        let db_path = binary_db_path.map(Path::to_path_buf);
        let db = db_path
            .as_deref()
            .filter(|p| p.is_file())
            .and_then(|p| BinaryDb::open(p).ok());
        Self { store, db, db_path }
    }

    /// Uses an already opened binary DB, for tests.
    pub fn with_db(store: &'a SqliteStore, db: BinaryDb) -> Self {
        Self {
            store,
            db: Some(db),
            db_path: None,
        }
    }

    pub fn has_db(&self) -> bool {
        self.db.is_some()
    }

    pub fn db_path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    pub fn store(&self) -> &SqliteStore {
        self.store
    }

    /// Facts about one target hash from both stores, merged and annotated.
    pub fn facts_for_target(&self, target_hash: &str) -> Result<Vec<TargetFact>, MemoryError> {
        let game_id = self.store.game_for_target(target_hash)?.map(|g| g.id);
        let is_current = self
            .store
            .game_targets_for_hash(target_hash)?
            .is_none_or(|(_, current)| current);
        let mut facts = Vec::new();
        for fact in self.store.re_facts(target_hash, None, None, 100_000)? {
            facts.push(target_fact_from_re(&fact, game_id.clone(), is_current));
        }
        if let Some(db) = &self.db {
            let rows = db.facts(target_hash).map_err(db_err)?;
            for fact in rows {
                facts.push(target_fact_from_db(&fact, game_id.clone(), is_current));
            }
        }
        self.annotate_merge(facts)
    }

    fn annotate_merge(&self, mut facts: Vec<TargetFact>) -> Result<Vec<TargetFact>, MemoryError> {
        let mut groups: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
        for (i, fact) in facts.iter().enumerate() {
            groups
                .entry((fact.kind.to_ascii_lowercase(), normalize_key(&fact.key)))
                .or_default()
                .push(i);
        }
        for (idx, mut members) in groups {
            if members.len() <= 1 {
                continue;
            }
            let conflict = members
                .iter()
                .map(|&i| facts[i].value.trim().to_ascii_lowercase())
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                > 1;
            if conflict {
                for &i in &members {
                    facts[i].conflict = true;
                }
            }
            let structured = is_structured_kind(&idx.0);
            members.sort_by(|&a, &b| {
                let fa = &facts[a];
                let fb = &facts[b];
                rank_status(&fa.status)
                    .cmp(&rank_status(&fb.status))
                    .then_with(|| {
                        if structured {
                            let a_db = fa.source == "db";
                            let b_db = fb.source == "db";
                            b_db.cmp(&a_db)
                        } else {
                            fb.updated_at.cmp(&fa.updated_at)
                        }
                    })
                    .then_with(|| (fb.source == "db").cmp(&(fa.source == "db")))
                    .then_with(|| fa.source_id.cmp(&fb.source_id))
            });
            let winner = members[0];
            let winner_same_value = facts[winner].value.trim().to_ascii_lowercase();
            for &i in &members {
                if i == winner {
                    continue;
                }
                let same_value = facts[i].value.trim().to_ascii_lowercase() == winner_same_value;
                facts[i].outranked = true;
                let _ = same_value;
            }
        }
        facts.sort_by(|a, b| {
            rank_status(&a.status)
                .cmp(&rank_status(&b.status))
                .then_with(|| kind_order(&a.kind).cmp(&kind_order(&b.kind)))
                .then_with(|| a.key.cmp(&b.key))
                .then_with(|| (b.source == "db").cmp(&(a.source == "db")))
        });
        Ok(facts)
    }

    /// Crashes of every target hash in the game.
    pub fn crashes_for_game(&self, game_id: &str) -> Result<Vec<TargetCrash>, MemoryError> {
        let targets = self.store.game_targets(game_id)?;
        let mut out = Vec::new();
        for target in &targets {
            for crash in self
                .store
                .re_crashes(Some(&target.target_hash), None, 500)?
            {
                out.push(TargetCrash {
                    id: crash.id,
                    game_id: Some(game_id.to_string()),
                    signature: crash.signature,
                    target_hash: crash.target_hash,
                    exception_code: crash.exception_code,
                    exception_name: crash.exception_name,
                    module: crash.module,
                    rva: crash.rva,
                    root_cause: crash.root_cause,
                    fix_status: crash.fix_status.as_str().to_string(),
                    dump_path: crash.dump_path,
                    count: crash.count,
                    run_id: crash.run_id,
                    first_seen: crash.first_seen,
                    last_seen: crash.last_seen,
                });
            }
        }
        out.sort_by(|a, b| b.last_seen.cmp(&a.last_seen).then(a.id.cmp(&b.id)));
        Ok(out)
    }

    /// Recipe slots and mode/target for a game.
    pub fn recipe_for_game(&self, game_id: &str) -> Result<GameRecipe, MemoryError> {
        let records = self.store.records_for_game(game_id, false)?;
        let mut recipe = GameRecipe {
            mode: self
                .store
                .game_profile(game_id)?
                .and_then(|g| g.preferred_mode),
            target_hash: self
                .store
                .game_current_target(game_id)?
                .map(|t| t.target_hash),
            ..Default::default()
        };
        for record in records {
            if record.body.meta.topic != Some(Topic::Recipe) {
                continue;
            }
            let Some(slot) = record.body.meta.slot.as_deref() else {
                continue;
            };
            let entry = RecipeSlot {
                slot: slot.to_string(),
                record_id: record.id.0,
                action: record.body.note.clone(),
                context: record.body.context.clone(),
                confidence: record.confidence.value(),
                updated_at: record
                    .updated_at
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as i64),
            };
            match slot {
                "wb.build" => recipe.build = recipe.build.or(Some(entry)),
                "wb.launch" => recipe.launch = recipe.launch.or(Some(entry)),
                "wb.verify" => recipe.verify = recipe.verify.or(Some(entry)),
                "wb.menu" => recipe.menu = recipe.menu.or(Some(entry)),
                _ => {}
            }
        }
        Ok(recipe)
    }

    /// Per-game summary for the game list.
    pub fn games(&self) -> Result<Vec<GameSummary>, MemoryError> {
        let profiles = self.store.games()?;
        let mut out = Vec::with_capacity(profiles.len());
        for profile in profiles {
            let targets = self.store.game_targets(&profile.id)?;
            let current = targets.iter().find(|t| t.is_current).cloned();
            let mut facts = 0usize;
            let mut offsets = 0usize;
            let mut signatures = 0usize;
            let mut stale_facts = 0usize;
            for target in &targets {
                for fact in self.facts_for_target(&target.target_hash)? {
                    if fact.outranked || fact.status == "refuted" {
                        continue;
                    }
                    if fact.stale || !target.is_current {
                        stale_facts += 1;
                        continue;
                    }
                    facts += 1;
                    let kind = fact.kind.as_str();
                    if matches!(kind, "offset" | "field" | "binding") {
                        offsets += 1;
                    }
                    if kind == "signature" {
                        signatures += 1;
                    }
                }
            }
            let crashes = self.crashes_for_game(&profile.id)?;
            let open_crashes = crashes
                .iter()
                .filter(|c| matches!(c.fix_status.as_str(), "open" | "diagnosed"))
                .count();
            let recipe = self.recipe_for_game(&profile.id)?;
            let recipes = [recipe.build, recipe.launch, recipe.verify, recipe.menu]
                .into_iter()
                .flatten()
                .count();
            let records = self.store.records_for_game(&profile.id, false)?;
            let lessons = records
                .iter()
                .filter(|r| {
                    r.body.meta.topic != Some(Topic::Recipe)
                        && r.body.meta.topic != Some(Topic::Menu)
                        && r.body.meta.topic != Some(Topic::Tooling)
                })
                .count();
            let last_seen = targets.iter().map(|t| t.last_seen).max();
            let last_run_ms = self.store.latest_run_for_game(&profile.id)?;
            let stale = stale_facts > 0 || targets.iter().filter(|t| !t.is_current).count() > 0;
            out.push(GameSummary {
                id: profile.id,
                name: profile.name,
                exe_name: profile.exe_name,
                engine: profile.engine,
                anti_cheat: profile.anti_cheat,
                preferred_mode: profile.preferred_mode,
                notes: profile.notes,
                current_hash: current.as_ref().map(|t| t.target_hash.clone()),
                current_version: current.as_ref().and_then(|t| t.version_label.clone()),
                targets: targets.len(),
                facts,
                offsets,
                signatures,
                crashes: crashes.len(),
                open_crashes,
                recipes,
                stale_facts,
                lessons,
                stale,
                last_seen,
                last_run_ms,
            });
        }
        Ok(out)
    }

    /// Everything known about one game. `budget` caps the included brief preview.
    pub fn game(&self, game_id: &str, budget: usize) -> Result<Option<GameDetail>, MemoryError> {
        let Some(profile) = self.store.game_profile(game_id)? else {
            return Ok(None);
        };
        let targets = self.store.game_targets(game_id)?;
        let mut facts = Vec::new();
        let mut stale_facts = 0;
        for target in &targets {
            for fact in self.facts_for_target(&target.target_hash)? {
                if fact.stale || !target.is_current {
                    stale_facts += 1;
                }
                facts.push(fact);
            }
        }
        let crashes = self.crashes_for_game(game_id)?;
        let recipe = self.recipe_for_game(game_id)?;
        let records = self.store.records_for_game(game_id, false)?;
        let brief = self.game_brief(game_id, None, None, None, budget)?;
        Ok(Some(GameDetail {
            profile,
            stale_targets: targets.iter().filter(|t| !t.is_current).count(),
            targets,
            facts,
            crashes,
            recipe,
            records,
            brief,
            stale_facts,
        }))
    }

    /// Renders the compact deterministic game brief within `budget` tokens.
    pub fn game_brief(
        &self,
        game_id: &str,
        target_hash: Option<&str>,
        goal: Option<&str>,
        mode: Option<&str>,
        budget: usize,
    ) -> Result<GameBrief, MemoryError> {
        let profile = self
            .store
            .game_profile(game_id)?
            .ok_or_else(|| MemoryError::Backend(format!("no game has the id `{game_id}`")))?;
        let targets = self.store.game_targets(game_id)?;
        let current_hash = targets
            .iter()
            .find(|t| t.is_current)
            .map(|t| t.target_hash.clone());
        let selected = target_hash
            .map(str::to_string)
            .or_else(|| current_hash.clone());
        let crash_list = self.crashes_for_game(game_id)?;

        // Facts: primary rows for the selected/current target, then stale rows.
        let mut primary: Vec<(TargetFact, bool)> = Vec::new();
        for target in &targets {
            if let Some(hash) = target_hash
                && target.target_hash != *hash
            {
                continue;
            }
            let is_old = !target.is_current;
            for fact in self.facts_for_target(&target.target_hash)? {
                if fact.outranked || fact.status == "refuted" {
                    continue;
                }
                let stale = fact.stale || is_old;
                primary.push((fact, stale));
            }
        }
        let terms = goal.map(goal_terms).unwrap_or_default();
        primary.sort_by(|a, b| {
            let (fa, stale_a) = a;
            let (fb, stale_b) = b;
            stale_a
                .cmp(stale_b)
                .then_with(|| {
                    let ma = matches_goal(&terms, fa);
                    let mb = matches_goal(&terms, fb);
                    mb.cmp(&ma)
                })
                .then_with(|| rank_status(&fa.status).cmp(&rank_status(&fb.status)))
                .then_with(|| kind_order(&fa.kind).cmp(&kind_order(&fb.kind)))
                .then_with(|| fa.key.cmp(&fb.key))
        });

        let mut records: Vec<MemoryRecord> = self
            .store
            .records_for_game(game_id, false)?
            .into_iter()
            .filter(|r| {
                let topic = r.body.meta.topic;
                !matches!(
                    topic,
                    Some(Topic::Recipe) | Some(Topic::Menu) | Some(Topic::Tooling)
                ) || matches!(
                    r.body.kind,
                    RecordKind::Lesson
                        | RecordKind::Win
                        | RecordKind::Mistake
                        | RecordKind::Failure
                )
            })
            .collect();
        records.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then((b.status == RecordStatus::Active).cmp(&(a.status == RecordStatus::Active)))
                .then_with(|| {
                    b.confidence
                        .partial_cmp(&a.confidence)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        let recipe = self.recipe_for_game(game_id)?;

        let mut brief = GameBrief {
            game_id: profile.id.clone(),
            game: profile.name.clone(),
            target_hash: selected.clone(),
            limit: budget,
            ..Default::default()
        };
        if budget == 0 {
            brief.facts_omitted = primary.len();
            brief.crashes_omitted = crash_list
                .iter()
                .filter(|c| matches!(c.fix_status.as_str(), "open" | "diagnosed"))
                .count();
            brief.records_omitted = records.len();
            return Ok(brief);
        }

        let mut text = String::new();
        let mut used = 0usize;
        let mut header = format!(
            "Game memory: {} ({})",
            profile.name,
            if profile.exe_name.is_empty() {
                "unknown exe"
            } else {
                &profile.exe_name
            }
        );
        if let Some(hash) = &selected {
            header.push_str(&format!(" | target sha256:{}", &hash[..hash.len().min(12)]));
        } else {
            header.push_str(" | no target yet");
        }
        if let Some(mode) = mode.or(profile.preferred_mode.as_deref()) {
            header.push_str(&format!(" | mode {mode}"));
        }
        let header = if estimate_tokens(&header) > budget {
            let mut cut: String = header.chars().take(budget * 4).collect();
            while estimate_tokens(&cut) > budget {
                cut.pop();
            }
            cut
        } else {
            header
        };
        used += estimate_tokens(&header);
        text.push_str(&header);
        let mut profile_bits = Vec::new();
        if let Some(engine) = &profile.engine {
            profile_bits.push(format!("engine {engine}"));
        }
        if let Some(ac) = &profile.anti_cheat {
            profile_bits.push(format!("anti-cheat {ac}"));
        }
        if !profile_bits.is_empty() {
            let line = format!("- {}", profile_bits.join(", "));
            if push_line(&mut text, &mut used, &line, budget) {
                // included in header area
            }
        }

        // Confirmed current facts first: they are what the next run needs most.
        let fact_line = |fact: &TargetFact, is_old: bool| -> String {
            format!(
                "{} {} = {} ({}{}){}",
                fact.kind,
                fact.key,
                clip_chars(&fact.value, 100),
                fact.status,
                if fact.source == "db" { ", db" } else { ", re" },
                if is_old { " [old version]" } else { "" }
            )
        };
        let mut confirmed_section = SectionState::default();
        let mut other_section = SectionState::default();
        let mut stale_section = SectionState::default();
        for (fact, stale) in &primary {
            if *stale || fact.status != "confirmed" {
                continue;
            }
            let line = fact_line(fact, false);
            if confirmed_section.push("Facts:", &line, &mut text, &mut used, budget) {
                brief.facts_included += 1;
            } else {
                brief.facts_omitted += 1;
            }
        }

        // Open crashes section.
        let mut crash_section = SectionState::default();
        let open_crashes: Vec<&TargetCrash> = crash_list
            .iter()
            .filter(|c| matches!(c.fix_status.as_str(), "open" | "diagnosed"))
            .collect();
        for crash in &open_crashes {
            let mut line = format!(
                "crash {} {} x{} [{}]",
                crash.signature, crash.exception_name, crash.count, crash.fix_status
            );
            if let Some(cause) = &crash.root_cause {
                line.push_str(&format!(": {}", clip_chars(cause, 120)));
            }
            if crash_section.push("Open crashes:", &line, &mut text, &mut used, budget) {
                brief.crashes_included += 1;
            } else {
                brief.crashes_omitted += 1;
            }
        }

        // Recipe section.
        let mut recipe_section = SectionState::default();
        let mut slots: Vec<(&str, &str)> = Vec::new();
        if let Some(s) = &recipe.build {
            slots.push(("build", s.action.as_str()));
        }
        if let Some(s) = &recipe.launch {
            slots.push(("launch", s.action.as_str()));
        }
        if let Some(s) = &recipe.verify {
            slots.push(("verify", s.action.as_str()));
        }
        if let Some(s) = &recipe.menu {
            slots.push(("menu", s.action.as_str()));
        }
        for (name, action) in slots {
            let line = format!("{name}: {}", clip_chars(action, 160));
            recipe_section.push("Recipe:", &line, &mut text, &mut used, budget);
        }

        // Game notes / lessons.
        let mut note_section = SectionState::default();
        for record in &records {
            let line = render_compact_line(record);
            // Never show a line twice.
            if text.contains(&line) {
                continue;
            }
            if note_section.push("Game notes:", &line, &mut text, &mut used, budget) {
                brief.records_included += 1;
                brief.record_ids.push(record.id.0);
            } else {
                brief.records_omitted += 1;
            }
        }

        // Remaining observed/inferred current facts, then stale previous-version facts.
        for (fact, stale) in &primary {
            if *stale || fact.status == "confirmed" {
                continue;
            }
            let line = fact_line(fact, false);
            if other_section.push("Other facts:", &line, &mut text, &mut used, budget) {
                brief.facts_included += 1;
            } else {
                brief.facts_omitted += 1;
            }
        }
        for (fact, stale) in &primary {
            if !*stale {
                continue;
            }
            let line = fact_line(fact, true);
            if stale_section.push("Old version facts:", &line, &mut text, &mut used, budget) {
                brief.facts_included += 1;
                brief.stale_included += 1;
            } else {
                brief.facts_omitted += 1;
            }
        }

        let omitted_total = brief.facts_omitted + brief.crashes_omitted + brief.records_omitted;
        if omitted_total > 0 {
            let line = format!(
                "... {omitted_total} more item{} omitted (facts {}, crashes {}, notes {})",
                if omitted_total == 1 { "" } else { "s" },
                brief.facts_omitted,
                brief.crashes_omitted,
                brief.records_omitted
            );
            let _ = push_line(&mut text, &mut used, &line, budget);
        }
        brief.tokens = estimate_tokens(&text);
        brief.text = text;
        Ok(brief)
    }

    /// Search lines about target facts and crashes, for `memory_search` and `memory search`.
    pub fn search_targets(
        &self,
        query: &str,
        game_id: Option<&str>,
        target_hash: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>, MemoryError> {
        let terms = goal_terms(query);
        let mut hashes: Vec<String> = Vec::new();
        if let Some(hash) = target_hash {
            hashes.push(hash.to_string());
        } else if let Some(game) = game_id {
            for target in self.store.game_targets(game)? {
                if target.is_current || hashes.len() < 4 {
                    hashes.push(target.target_hash);
                }
            }
        } else {
            for target in self.store.re_all_targets()? {
                hashes.push(target.target.hash);
            }
        }
        hashes.sort();
        hashes.dedup();
        let mut hits: Vec<(u8, String)> = Vec::new();
        for hash in &hashes {
            for fact in self.facts_for_target(hash)? {
                if fact.outranked || fact.status == "refuted" {
                    continue;
                }
                let hay = format!("{} {} {} {}", fact.kind, fact.key, fact.value, fact.status)
                    .to_ascii_lowercase();
                if !terms.is_empty() && !terms.iter().any(|t| hay.contains(t.as_str())) {
                    continue;
                }
                let line = format!(
                    "fact [{}] {} {} = {} ({})",
                    fact.status,
                    fact.kind,
                    fact.key,
                    clip_chars(&fact.value, 120),
                    fact.source
                );
                hits.push((rank_status(&fact.status), line));
            }
            for crash in self.store.re_crashes(Some(hash), None, 50)? {
                let hay = format!(
                    "{} {} {} {}",
                    crash.signature,
                    crash.exception_name,
                    crash.module,
                    crash.root_cause.as_deref().unwrap_or("")
                )
                .to_ascii_lowercase();
                if !terms.is_empty() && !terms.iter().any(|t| hay.contains(t.as_str())) {
                    continue;
                }
                let line = format!(
                    "crash [{}] {} {} x{}: {}",
                    crash.fix_status,
                    crash.signature,
                    crash.exception_name,
                    crash.count,
                    clip_chars(
                        crash.root_cause.as_deref().unwrap_or("no cause recorded"),
                        100
                    )
                );
                hits.push((0, line));
            }
        }
        hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        hits.dedup_by(|a, b| a.1 == b.1);
        Ok(hits.into_iter().take(limit).map(|(_, line)| line).collect())
    }

    /// Targets in either database that are not linked to a game yet.
    pub fn unlinked_targets(&self) -> Result<Vec<UnlinkedTarget>, MemoryError> {
        let linked: std::collections::HashSet<String> =
            self.store.all_game_target_hashes()?.into_iter().collect();
        let mut out: Vec<UnlinkedTarget> = Vec::new();
        for seen in self.store.re_all_targets()? {
            if linked.contains(&seen.target.hash) {
                continue;
            }
            let facts = self
                .store
                .re_facts(&seen.target.hash, None, None, 10_000)?
                .len();
            out.push(UnlinkedTarget {
                hash: seen.target.hash,
                path: seen.target.path,
                kind: seen.target.kind,
                arch: seen.target.arch,
                size: seen.target.size,
                source: "re".into(),
                facts,
                last_seen: seen.last_seen,
            });
        }
        if let Some(db) = &self.db {
            for bin in db.binaries().map_err(db_err)? {
                if linked.contains(&bin.binary_id) {
                    continue;
                }
                let facts = db.facts(&bin.binary_id).map_err(db_err)?.len();
                out.push(UnlinkedTarget {
                    hash: bin.binary_id,
                    path: bin.path,
                    kind: "binary".into(),
                    arch: bin.arch,
                    size: bin.size,
                    source: "db".into(),
                    facts,
                    last_seen: bin.updated_at as i64,
                });
            }
        }
        out.sort_by(|a, b| b.last_seen.cmp(&a.last_seen).then(a.hash.cmp(&b.hash)));
        Ok(out)
    }
}

#[derive(Default)]
struct SectionState {
    started: bool,
}

impl SectionState {
    fn push(
        &mut self,
        heading: &str,
        line: &str,
        text: &mut String,
        used: &mut usize,
        budget: usize,
    ) -> bool {
        let mut add = format!("\n- {line}");
        if !self.started {
            add = format!("\n{heading}{add}");
        }
        let cost = estimate_tokens(&add);
        if *used + cost > budget {
            return false;
        }
        if !self.started {
            text.push_str(&format!("\n{heading}"));
            self.started = true;
        }
        text.push_str(&format!("\n- {line}"));
        *used += cost;
        true
    }
}

fn push_line(text: &mut String, used: &mut usize, line: &str, budget: usize) -> bool {
    let add = format!("\n- {line}");
    let cost = estimate_tokens(&add);
    if *used + cost > budget {
        return false;
    }
    text.push_str(&add);
    *used += cost;
    true
}

fn goal_terms(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split(|c: char| !c.is_alphanumeric() && c != '_') {
        let lower = word.to_ascii_lowercase();
        if lower.len() >= 3 && !out.contains(&lower) {
            out.push(lower);
        }
    }
    out.truncate(16);
    out
}

fn matches_goal(terms: &[String], fact: &TargetFact) -> bool {
    if terms.is_empty() {
        return false;
    }
    let hay = format!("{} {} {}", fact.kind, fact.key, fact.value).to_ascii_lowercase();
    terms.iter().any(|t| hay.contains(t.as_str()))
}

impl SqliteStore {
    /// Finds a game target row by hash, returning `(game_id, is_current)`.
    pub fn game_targets_for_hash(&self, hash: &str) -> Result<Option<(String, bool)>, MemoryError> {
        self.conn
            .query_row(
                "SELECT game_id, is_current FROM game_targets WHERE target_hash = ?1 ORDER BY is_current DESC, last_seen DESC LIMIT 1",
                params![hash],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0)),
            )
            .optional()
            .map_err(backend)
    }

    /// Every target hash linked to any game.
    pub fn all_game_target_hashes(&self) -> Result<Vec<String>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT target_hash FROM game_targets ORDER BY target_hash")
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![], |row| row.get::<_, String>(0))
            .map_err(backend)?;
        rows.collect::<Result<_, _>>().map_err(backend)
    }

    /// The newest time any run touched a target of this game, from `re_target_runs`.
    pub fn latest_run_for_game(&self, game_id: &str) -> Result<Option<i64>, MemoryError> {
        self.conn
            .query_row(
                "SELECT MAX(r.at) FROM re_target_runs r JOIN game_targets g ON g.target_hash = r.target_hash WHERE g.game_id = ?1",
                params![game_id],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()
            .map_err(backend)
            .map(Option::flatten)
    }

    /// One target row, for callers that need a target's game id.
    pub fn game_target(&self, hash: &str) -> Result<Option<GameTarget>, MemoryError> {
        self.conn
            .query_row(
                &format!("SELECT {TARGET_COLUMNS} FROM game_targets WHERE target_hash = ?1 ORDER BY is_current DESC, last_seen DESC LIMIT 1"),
                params![hash],
                target_from_row,
            )
            .optional()
            .map_err(backend)
    }

    /// Stored targets with their seen times, for the overview and stale list.
    pub fn target_seen_all(&self) -> Result<Vec<ReTargetSeen>, MemoryError> {
        self.re_all_targets()
    }

    /// Game-scoped or target-linked records relevant to a game run.
    pub fn game_scope(&self, game_id: &str) -> Scope {
        Scope::Game(game_id.to_string())
    }

    /// A fresh `PlatformTag` helper for callers listing facts.
    pub fn current_platform() -> PlatformTag {
        PlatformTag::current()
    }

    /// Active recipe slot records for a game (for tests and the CLI).
    pub fn recipe_records_for_game(&self, game_id: &str) -> Result<Vec<MemoryRecord>, MemoryError> {
        let mut out = self.records_for_game(game_id, false)?;
        out.retain(|r| r.body.meta.topic == Some(Topic::Recipe));
        Ok(out)
    }
}

// A game-scoped record's slot is `record.body.meta.slot`.
