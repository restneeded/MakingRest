//! Game profiles, target versions, and the unified target-memory read model.
//!
//! Cheat knowledge lives in two stores: `binary.db` (versioned structured facts written
//! by the workbench) and `re_*` tables in `memory.db` (reverse engineering evidence,
//! findings, and crashes). `TargetMemory` reads both behind one view and renders the
//! deterministic game brief a cheat run receives.

use crate::brief_cache::{self, BriefCache, BriefKey, Generation};
use crate::briefing::{estimate_tokens, render_compact_line};
use crate::identity::{
    file_name, install_root, is_distinctive_launcher, is_generic_module, module_name,
    normalized_arch, normalized_path, roots_agree, stem_of, target_role,
};
use crate::matching::{FactQuery, Match};
use crate::re_evidence::{ReFact, ReTarget, ReTargetSeen};
use crate::sqlite::backend;
use crate::{
    Evidence, MemoryError, MemoryRecord, MemoryStore, Origin, Placed as PlacedRecord, PlatformTag,
    Proposed, RecordId, RecordKind, RecordStatus, Scope, SqliteStore, Topic, normalize_key,
};
use makingrest_bindb::BinaryDb;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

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
    pub install_root: String,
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
    /// Launcher, engine, client, server, or module. A label only: versions are compared
    /// per `module` and `arch`.
    pub role: String,
    /// Lower case file name. One version of each module and architecture is current.
    pub module: String,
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

/// The slot that holds a game's preferred route: the provider or path a run works through.
pub const ROUTE_SLOT: &str = "route.preferred";

/// Longest route name, in bytes.
const ROUTE_NAME_MAX: usize = 64;

/// The route chosen for a game, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreferredRoute {
    pub record_id: u64,
    pub route: String,
    pub reason: Option<String>,
    pub run_id: Option<String>,
    pub updated_at: i64,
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

struct LoadedGame {
    profile: GameProfile,
    targets: Vec<GameTarget>,
    facts: Vec<TargetFact>,
    crashes: Vec<TargetCrash>,
    recipe: GameRecipe,
    records: Vec<MemoryRecord>,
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
        conflict: fact.conflict,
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

pub fn exe_name_of(path: &str) -> String {
    file_name(path).to_string()
}

pub(crate) fn slugify(text: &str) -> String {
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

pub(crate) fn generic_profile_name(name: &str, exe_name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    let stem = game_name_from_exe(exe_name).to_ascii_lowercase();
    name.is_empty()
        || name == "game"
        || name == stem
        || name.ends_with("-cheat")
        || name.ends_with("-cheats")
        || name.ends_with("_cheat")
        || name.ends_with("_cheats")
}

/// Names a target after its executable, or after its install folder when the file name is
/// one that many games share. CS2's client.dll is named from the game folder.
pub(crate) fn game_name_from_target(path: &str) -> String {
    let name = game_name_from_exe(&exe_name_of(path));
    if !is_generic_module(&name) {
        return name;
    }
    install_root(path).folder.unwrap_or(name)
}
fn canonical_game_id(conn: &Connection, id: &str) -> Result<String, MemoryError> {
    conn.query_row(
        "SELECT game_id FROM game_aliases WHERE old_id = ?1",
        params![id],
        |row| row.get(0),
    )
    .optional()
    .map_err(backend)
    .map(|found| found.unwrap_or_else(|| id.to_string()))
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

/// A free id for a new game. The ids of merged profiles stay taken, since they still
/// lead to the game they were merged into.
pub(crate) fn unique_game_id(conn: &Connection, base: &str) -> Result<String, MemoryError> {
    let base = slugify(base);
    let mut candidate = base.clone();
    let mut n = 2;
    loop {
        let taken: bool = conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM games WHERE id = ?1)
                     OR EXISTS (SELECT 1 FROM game_aliases WHERE old_id = ?1)",
                params![candidate],
                |row| row.get(0),
            )
            .map_err(backend)?;
        if !taken {
            return Ok(candidate);
        }
        candidate = format!("{base}-{n}");
        n += 1;
    }
}

pub(crate) fn insert_game(
    conn: &Connection,
    id: &str,
    name: &str,
    exe_name: &str,
    install_root: &str,
    created_at: i64,
    updated_at: i64,
) -> Result<(), MemoryError> {
    conn.execute(
        "INSERT INTO games (id, name, exe_name, engine, anti_cheat, preferred_mode, notes, install_root, created_at, updated_at)
         VALUES (?1, ?2, ?3, NULL, NULL, NULL, NULL, ?4, ?5, ?6)",
        params![id, name, exe_name, install_root, created_at, updated_at],
    )
    .map_err(backend)?;
    Ok(())
}

pub(crate) fn game_ids(conn: &Connection) -> Result<Vec<String>, MemoryError> {
    let mut stmt = conn
        .prepare("SELECT id FROM games ORDER BY id")
        .map_err(backend)?;
    let rows = stmt.query_map([], |row| row.get(0)).map_err(backend)?;
    rows.collect::<Result<_, _>>().map_err(backend)
}

/// The game a binary at `path` belongs to: the one that already holds this path, then the
/// one installed in its folder, then the one whose distinctive launcher name it has, as
/// long as nothing says they are different installs.
pub(crate) fn matching_game(conn: &Connection, path: &str) -> Result<Option<String>, MemoryError> {
    let held: Vec<(String, String)> = conn
        .prepare(
            "SELECT game_id, exe_path FROM game_targets
             ORDER BY is_current DESC, last_seen DESC, game_id, target_hash",
        )
        .map_err(backend)?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(backend)?
        .collect::<Result<_, _>>()
        .map_err(backend)?;
    let want = normalized_path(path);
    if let Some((game, _)) = held.iter().find(|(_, seen)| normalized_path(seen) == want) {
        return Ok(Some(game.clone()));
    }

    // Every root each game is known at. An install that moved has more than one.
    let profiles: Vec<(String, String, String)> = conn
        .prepare("SELECT id, exe_name, install_root FROM games ORDER BY id")
        .map_err(backend)?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .map_err(backend)?
        .collect::<Result<_, _>>()
        .map_err(backend)?;
    let mut roots: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (game, _, root) in &profiles {
        roots.entry(game).or_default().push(root.clone());
    }
    for (game, seen) in &held {
        roots.entry(game).or_default().push(install_root(seen).key);
    }
    let root = install_root(path).key;
    if !root.is_empty() {
        let owner = profiles
            .iter()
            .map(|(game, _, own)| {
                let here = roots[game.as_str()].iter().filter(|r| **r == root).count();
                (game, *own == root, here)
            })
            .filter(|(_, _, here)| *here > 0)
            .max_by_key(|(game, own, here)| (*own, *here, std::cmp::Reverse(*game)));
        if let Some((game, _, _)) = owner {
            return Ok(Some(game.clone()));
        }
    }

    let module = module_name(path);
    if !is_distinctive_launcher(&module) {
        return Ok(None);
    }
    let mut named = profiles.iter().filter(|(game, exe_name, _)| {
        let same_name = module_name(exe_name) == module
            || held
                .iter()
                .any(|(holder, seen)| holder == game && module_name(seen) == module);
        let known: Vec<&String> = roots[game.as_str()]
            .iter()
            .filter(|known| !known.is_empty())
            .collect();
        same_name
            && (known.is_empty() || known.iter().any(|known| roots_agree(known.as_str(), &root)))
    });
    Ok(match (named.next(), named.next()) {
        (Some((game, _, _)), None) => Some(game.clone()),
        _ => None,
    })
}

/// How the stale reason of a fact about a replaced build starts. Only marks that start
/// this way are ever cleared again by a version change.
pub(crate) const NEWER_VERSION: &str = "newer version ";

/// The module and architecture pairs of a game. Each has its own current version.
pub(crate) fn module_slots(
    conn: &Connection,
    game: &str,
) -> Result<Vec<(String, String)>, MemoryError> {
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT module, arch FROM game_targets WHERE game_id = ?1 ORDER BY module, arch",
        )
        .map_err(backend)?;
    let rows = stmt
        .query_map(params![game], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(backend)?;
    rows.collect::<Result<_, _>>().map_err(backend)
}

/// Makes `hash` the only current version of a module, or the build seen last when no hash
/// is given. Returns the current hash.
pub(crate) fn set_current(
    conn: &Connection,
    game: &str,
    module: &str,
    arch: &str,
    hash: Option<&str>,
) -> Result<Option<String>, MemoryError> {
    let current = match hash {
        Some(hash) => Some(hash.to_string()),
        None => conn
            .query_row(
                "SELECT target_hash FROM game_targets WHERE game_id = ?1 AND module = ?2 AND arch = ?3
                 ORDER BY last_seen DESC, is_current DESC, first_seen DESC, target_hash LIMIT 1",
                params![game, module, arch],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend)?,
    };
    if let Some(current) = &current {
        // The old one goes first: the index allows one current version at a time.
        conn.execute(
            "UPDATE game_targets SET is_current = 0
              WHERE game_id = ?1 AND module = ?2 AND arch = ?3 AND is_current <> 0 AND target_hash <> ?4",
            params![game, module, arch, current],
        )
        .map_err(backend)?;
        conn.execute(
            "UPDATE game_targets SET is_current = 1
              WHERE game_id = ?1 AND target_hash = ?2 AND is_current <> 1",
            params![game, current],
        )
        .map_err(backend)?;
    }
    Ok(current)
}

/// Marks facts about replaced builds of a module stale and returns how many it marked. A
/// build that is still current in another game keeps its facts.
pub(crate) fn stale_old_versions(
    conn: &Connection,
    game: &str,
    module: &str,
    arch: &str,
    current: &str,
    now: Option<i64>,
) -> Result<usize, MemoryError> {
    let short: String = current.chars().take(12).collect();
    conn.execute(
        "UPDATE re_facts SET stale = 1, stale_reason = ?5, updated_at = COALESCE(?6, updated_at)
          WHERE stale = 0
            AND target_hash IN (SELECT target_hash FROM game_targets
                                 WHERE game_id = ?1 AND module = ?2 AND arch = ?3 AND target_hash <> ?4)
            AND target_hash NOT IN (SELECT target_hash FROM game_targets WHERE is_current = 1)",
        params![
            game,
            module,
            arch,
            current,
            format!("{NEWER_VERSION}{short} is current"),
            now
        ],
    )
    .map_err(backend)
}

/// Settles which build of a module is current and what that means for stored facts.
/// Returns how many facts became stale.
fn settle_module(
    conn: &Connection,
    game: &str,
    module: &str,
    arch: &str,
    hash: Option<&str>,
    now: Option<i64>,
) -> Result<usize, MemoryError> {
    let Some(current) = set_current(conn, game, module, arch, hash)? else {
        return Ok(0);
    };
    conn.execute(
        "UPDATE re_facts SET stale = 0, stale_reason = NULL
          WHERE target_hash = ?1 AND stale = 1 AND stale_reason LIKE ?2 || '%'",
        params![current, NEWER_VERSION],
    )
    .map_err(backend)?;
    stale_old_versions(conn, game, module, arch, &current, now)
}

struct Placed {
    /// The build this one replaced as current.
    previous: Option<String>,
    stale_facts: usize,
}

/// Stores a target under its game and module. It becomes current when `take_over` is set
/// or the module has no current version.
fn place_target(
    conn: &Connection,
    game: &str,
    target: &ReTarget,
    take_over: bool,
    now: i64,
) -> Result<Placed, MemoryError> {
    let module = module_name(&target.path);
    let arch = normalized_arch(target.arch.as_deref());
    let old_slot: Option<(String, String)> = conn
        .query_row(
            "SELECT module, arch FROM game_targets WHERE game_id = ?1 AND target_hash = ?2",
            params![game, target.hash],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(backend)?;
    let current: Option<String> = conn
        .query_row(
            "SELECT target_hash FROM game_targets
              WHERE game_id = ?1 AND module = ?2 AND arch = ?3 AND is_current = 1",
            params![game, module, arch],
            |row| row.get(0),
        )
        .optional()
        .map_err(backend)?;
    // Written as not current first, so a target that changes slot can not collide with
    // the current version there.
    conn.execute(
        "INSERT INTO game_targets (game_id, target_hash, exe_path, arch, size, version_label, role, module, is_current, first_seen, last_seen)
         VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, 0, ?8, ?8)
         ON CONFLICT(game_id, target_hash) DO UPDATE SET
           exe_path = excluded.exe_path, arch = excluded.arch, role = excluded.role,
           module = excluded.module, is_current = 0, last_seen = excluded.last_seen,
           size = CASE WHEN excluded.size <> 0 THEN excluded.size ELSE game_targets.size END",
        params![
            game,
            target.hash,
            target.path,
            arch,
            target.size as i64,
            target_role(&target.path),
            module,
            now
        ],
    )
    .map_err(backend)?;
    let next = current
        .clone()
        .filter(|_| !take_over)
        .unwrap_or_else(|| target.hash.clone());
    let stale_facts = settle_module(conn, game, &module, arch, Some(&next), Some(now))?;
    if let Some((old_module, old_arch)) = old_slot
        && (old_module != module || old_arch != arch)
    {
        settle_module(conn, game, &old_module, &old_arch, None, Some(now))?;
    }
    Ok(Placed {
        previous: current.filter(|current| *current != next),
        stale_facts,
    })
}

/// Moves everything `other` holds into `keep` and leaves its id and name as aliases. The
/// caller holds the transaction and settles the versions afterwards.
pub(crate) fn merge_game_rows(
    conn: &Connection,
    keep: &str,
    other: &str,
    now: i64,
) -> Result<(), MemoryError> {
    conn.execute(
        "INSERT INTO game_targets (game_id, target_hash, exe_path, arch, size, version_label, role, module, is_current, first_seen, last_seen)
         SELECT ?1, target_hash, exe_path, arch, size, version_label, role, module, 0, first_seen, last_seen
         FROM game_targets WHERE game_id = ?2
         ON CONFLICT(game_id, target_hash) DO UPDATE SET
           first_seen = MIN(first_seen, excluded.first_seen),
           last_seen = MAX(last_seen, excluded.last_seen)",
        params![keep, other],
    )
    .map_err(backend)?;
    conn.execute(
        "DELETE FROM game_targets WHERE game_id = ?1",
        params![other],
    )
    .map_err(backend)?;
    conn.execute(
        "UPDATE records SET scope = ?1, project_id = NULL, game_id = ?2, updated_at = ?3 WHERE scope = ?4",
        params![format!("game:{keep}"), keep, now, format!("game:{other}")],
    )
    .map_err(backend)?;
    conn.execute(
        "UPDATE records SET game_id = ?1, project_id = CASE WHEN scope LIKE 'game:%' THEN NULL ELSE project_id END, updated_at = ?2 WHERE game_id = ?3",
        params![keep, now, other],
    )
    .map_err(backend)?;
    conn.execute(
        "UPDATE candidates SET game_id = ?1 WHERE game_id = ?2",
        params![keep, other],
    )
    .map_err(backend)?;
    conn.execute(
        "UPDATE game_aliases SET game_id = ?1 WHERE game_id = ?2",
        params![keep, other],
    )
    .map_err(backend)?;
    conn.execute(
        "INSERT OR REPLACE INTO game_aliases (old_id, old_name, game_id)
         SELECT id, name, ?1 FROM games WHERE id = ?2",
        params![keep, other],
    )
    .map_err(backend)?;
    conn.execute(
        "UPDATE games SET
           engine = COALESCE(games.engine, old.engine),
           anti_cheat = COALESCE(games.anti_cheat, old.anti_cheat),
           preferred_mode = COALESCE(games.preferred_mode, old.preferred_mode),
           notes = COALESCE(games.notes, old.notes),
           install_root = COALESCE(NULLIF(games.install_root, ''), old.install_root),
           updated_at = ?3
         FROM games AS old WHERE games.id = ?1 AND old.id = ?2",
        params![keep, other, now],
    )
    .map_err(backend)?;
    conn.execute("DELETE FROM games WHERE id = ?1", params![other])
        .map_err(backend)?;
    Ok(())
}

fn game_profile_name(conn: &Connection, id: &str) -> Result<Option<String>, MemoryError> {
    conn.query_row("SELECT name FROM games WHERE id = ?1", params![id], |row| {
        row.get(0)
    })
    .optional()
    .map_err(backend)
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
        install_root: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

const PROFILE_COLUMNS: &str = "id, name, exe_name, engine, anti_cheat, preferred_mode, notes, install_root, created_at, updated_at";

fn target_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GameTarget> {
    Ok(GameTarget {
        game_id: row.get(0)?,
        target_hash: row.get(1)?,
        exe_path: row.get(2)?,
        arch: row.get(3)?,
        size: row.get::<_, i64>(4)? as u64,
        version_label: row.get(5)?,
        role: row.get(6)?,
        is_current: row.get::<_, i64>(7)? != 0,
        first_seen: row.get(8)?,
        last_seen: row.get(9)?,
        module: row.get(10)?,
    })
}

const TARGET_COLUMNS: &str = "game_id, target_hash, exe_path, arch, size, version_label, role, is_current, first_seen, last_seen, module";

fn preferred_current_target(targets: &[GameTarget]) -> Option<&GameTarget> {
    targets
        .iter()
        .filter(|target| target.is_current && target.role == "launcher")
        .max_by_key(|target| target.last_seen)
        .or_else(|| {
            targets
                .iter()
                .filter(|target| target.is_current)
                .max_by_key(|target| target.last_seen)
        })
}

/// The modules a run on this game works with: the current build of each. Older builds are
/// left out, except the one that is `active` because the caller asked about it.
fn modules_in_view<'t>(targets: &'t [GameTarget], active: Option<&str>) -> Vec<&'t GameTarget> {
    targets
        .iter()
        .filter(|target| target.is_current || active == Some(target.target_hash.as_str()))
        .collect()
}

/// Where a fact or crash holds and what speaks against it, to end a result line with:
/// ` [client.dll 1a2b3c4d] [stale] [conflict]`. A build without a version label is named
/// by the start of its hash.
fn standing_label(target: &GameTarget, stale: bool, conflict: bool) -> String {
    let hash: String = target.target_hash.chars().take(8).collect();
    let version = target.version_label.as_deref().unwrap_or(&hash);
    let mut label = format!(" [{} {version}]", target.module);
    if !target.is_current {
        label.push_str(" [old version]");
    } else if stale {
        label.push_str(" [stale]");
    }
    if conflict {
        label.push_str(" [conflict]");
    }
    label
}

fn is_open_crash(fix_status: &str) -> bool {
    matches!(fix_status, "open" | "diagnosed")
}

/// Class and field layouts are searchable analysis data, not individual game-memory lessons.
/// They still enter a brief when relevant to its goal, but do not swamp its omission count.
fn is_bulk_analysis_fact(kind: &str) -> bool {
    matches!(kind.to_ascii_lowercase().as_str(), "class" | "field")
}

/// A fact on its way into the brief.
struct BriefFact<'a> {
    fact: &'a TargetFact,
    target: &'a GameTarget,
    stale: bool,
    relevance: Match,
}

impl BriefFact<'_> {
    /// What the brief ranks by before anything else: fresh, about the goal, and sure.
    fn tier(&self) -> (bool, Reverse<Match>, u8) {
        (
            self.stale,
            Reverse(self.relevance),
            rank_status(&self.fact.status),
        )
    }

    /// Whether it belongs at the top of the brief: confirmed, or named by the goal.
    fn leads(&self) -> bool {
        !self.stale && (self.fact.status == "confirmed" || self.relevance.names_the_key())
    }

    fn line(&self) -> String {
        format!(
            "{} {} = {} ({}, {}){}",
            self.fact.kind,
            self.fact.key,
            clip_chars(&self.fact.value, 100),
            self.fact.status,
            self.fact.source,
            standing_label(self.target, self.stale, self.fact.conflict)
        )
    }
}

/// Orders facts for the brief. Modules take turns within a tier, the active one first, so
/// a launcher with many facts can not push out the few about the module that matters.
fn rank_for_brief<'a>(facts: Vec<BriefFact<'a>>, active: Option<&str>) -> Vec<BriefFact<'a>> {
    let mut facts = facts;
    facts.sort_by(|a, b| {
        a.tier()
            .cmp(&b.tier())
            .then_with(|| a.fact.conflict.cmp(&b.fact.conflict))
            .then_with(|| kind_order(&a.fact.kind).cmp(&kind_order(&b.fact.kind)))
            .then_with(|| b.fact.updated_at.cmp(&a.fact.updated_at))
            .then_with(|| a.fact.key.cmp(&b.fact.key))
    });
    let mut turns: HashMap<_, usize> = HashMap::new();
    let mut ranked: Vec<(usize, BriefFact)> = facts
        .into_iter()
        .map(|entry| {
            let taken = turns
                .entry((entry.tier(), entry.target.target_hash.as_str()))
                .or_default();
            *taken += 1;
            (*taken, entry)
        })
        .collect();
    ranked.sort_by_key(|(turn, entry)| {
        let is_active = active == Some(entry.target.target_hash.as_str());
        (entry.tier(), *turn, !is_active)
    });
    ranked.into_iter().map(|(_, entry)| entry).collect()
}

/// A fact or crash that matched a search, with what it is ranked by.
struct SearchHit {
    relevance: Match,
    status: u8,
    stale: bool,
    conflict: bool,
    active: bool,
    updated_at: i64,
    line: String,
}

impl SqliteStore {
    /// One game profile by id.
    pub fn game_profile(&self, id: &str) -> Result<Option<GameProfile>, MemoryError> {
        self.conn
            .query_row(
                &format!("SELECT {PROFILE_COLUMNS} FROM games WHERE id = COALESCE((SELECT game_id FROM game_aliases WHERE old_id = ?1), ?1)"),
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
                    "SELECT {PROFILE_COLUMNS} FROM games WHERE id = (SELECT game_id FROM game_targets WHERE target_hash = ?1 ORDER BY is_current DESC, last_seen DESC LIMIT 1)"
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
        if let Some(id) = self.conn
            .query_row(
                "SELECT game_id FROM game_aliases WHERE old_name = ?1 COLLATE NOCASE ORDER BY old_id LIMIT 1",
                params![q],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(backend)?
        {
            return self.game_profile(&id);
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
        let game_id = canonical_game_id(&self.conn, game_id)?;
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
        Ok(preferred_current_target(&self.game_targets(game_id)?).cloned())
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
                    game.id,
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

    /// Merges `other` into `keep`, preserving old profile ids and names as aliases.
    pub fn game_merge(&mut self, keep: &str, other: &str) -> Result<GameProfile, MemoryError> {
        let resolve = |id: &str| -> Result<String, MemoryError> {
            self.game_profile(id)?
                .map(|game| game.id)
                .ok_or_else(|| MemoryError::Backend(format!("no game has the id `{id}`")))
        };
        let (keep, other) = (resolve(keep)?, resolve(other)?);
        if keep == other {
            return Err(MemoryError::Backend(
                "a game can not be merged with itself".into(),
            ));
        }
        let now = self.clock.now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        merge_game_rows(&tx, &keep, &other, now)?;
        for (module, arch) in module_slots(&tx, &keep)? {
            settle_module(&tx, &keep, &module, &arch, None, None)?;
        }
        tx.commit().map_err(backend)?;
        self.game_profile(&keep)?
            .ok_or_else(|| MemoryError::Backend("the kept game vanished".into()))
    }

    /// Links a probed target to a game, creating the game when needed. A new hash becomes
    /// the current version of its module and marks facts about older versions stale.
    pub fn link_target_to_game(&self, target: &ReTarget) -> Result<TargetLink, MemoryError> {
        let now = self.clock.now_ms();
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(backend)?;
        let link = Self::link_target_to_game_inner(&tx, target, now)?;
        tx.commit().map_err(backend)?;
        Ok(link)
    }

    pub(crate) fn link_target_to_game_inner(
        conn: &Connection,
        target: &ReTarget,
        now: i64,
    ) -> Result<TargetLink, MemoryError> {
        if !is_executable_kind(&target.kind) {
            return Ok(TargetLink::default());
        }
        let exe_name = exe_name_of(&target.path);
        let root = install_root(&target.path).key;
        let (game_id, game_name, created_game) = match matching_game(conn, &target.path)? {
            Some(id) => {
                let name =
                    game_profile_name(conn, &id)?.unwrap_or_else(|| game_name_from_exe(&exe_name));
                (id, name, false)
            }
            None => {
                let name = game_name_from_target(&target.path);
                let id = unique_game_id(conn, &name)?;
                insert_game(conn, &id, &name, &exe_name, &root, now, now)?;
                (id, name, true)
            }
        };
        let placed = place_target(conn, &game_id, target, true, now)?;
        conn.execute(
            "UPDATE games SET updated_at = ?2,
                    install_root = CASE WHEN install_root = '' THEN ?3 ELSE install_root END
              WHERE id = ?1",
            params![game_id, now, root],
        )
        .map_err(backend)?;
        Ok(TargetLink {
            game_id: Some(game_id),
            game_name: Some(game_name),
            created_game,
            new_version: placed.previous.is_some(),
            previous_hash: placed.previous,
            stale_facts: placed.stale_facts,
        })
    }

    /// Assigns a target to an existing game or a new one named from `game_ref`. It only
    /// becomes the current version when its module has none.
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
        let mut target = if let Some(t) = self.re_target(hash)? {
            t
        } else if let Some(t) = fallback {
            t.clone()
        } else {
            return Err(MemoryError::Backend(format!(
                "no target with the hash `{hash}` was found"
            )));
        };
        target.hash = hash.to_string();
        let found = self.find_game(game_ref)?;
        let now = self.clock.now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        let game_id = match found {
            Some(game) => game.id,
            None => {
                let id = unique_game_id(&tx, game_ref)?;
                insert_game(
                    &tx,
                    &id,
                    game_ref,
                    &exe_name_of(&target.path),
                    &install_root(&target.path).key,
                    now,
                    now,
                )?;
                id
            }
        };
        place_target(&tx, &game_id, &target, false, now)?;
        tx.execute(
            "UPDATE games SET updated_at = ?2 WHERE id = ?1",
            params![game_id, now],
        )
        .map_err(backend)?;
        tx.commit().map_err(backend)?;
        self.game_profile(&game_id)?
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
        let game_id = canonical_game_id(&self.conn, game_id)?;
        let scope = format!("game:{game_id}");
        let sql = if include_inactive {
            "SELECT id FROM records WHERE (scope = ?1 OR game_id = ?2) ORDER BY id DESC"
        } else {
            "SELECT id FROM records WHERE (scope = ?1 OR game_id = ?2) AND status IN ('active', 'flagged') ORDER BY id DESC"
        };
        let ids = self.ids(sql, params![scope, game_id])?;
        self.get_all(ids)
    }

    /// Stores the route a run chose for a game. Only the parent run calls this: a subagent
    /// reports what it found and the parent decides. The same route confirms the stored
    /// choice and keeps its reason, another one replaces it.
    ///
    /// `route` is a short name such as `configured_bridge`: lower case letters, digits,
    /// `_`, `-`, and `.`. The three separators count as the same character.
    pub fn set_route_for_game(
        &mut self,
        game_id: &str,
        run_id: &str,
        route: &str,
        reason: &str,
    ) -> Result<PlacedRecord, MemoryError> {
        let game_id = self
            .game_profile(game_id)?
            .ok_or_else(|| MemoryError::Backend(format!("no game has the id `{game_id}`")))?
            .id;
        let route = route.trim();
        let named = route.contains(|c: char| c.is_ascii_alphanumeric())
            && route.len() <= ROUTE_NAME_MAX
            && route.chars().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-' | '.')
            });
        if !named {
            return Err(MemoryError::Backend(format!(
                "`{route}` is not a route name: use up to {ROUTE_NAME_MAX} lower case letters, digits, `_`, `-`, or `.`"
            )));
        }
        let reason = crate::redact(reason.trim()).as_str().to_string();
        // Canonical keys drop bare numbers and word endings and ignore slots. One joined
        // word keeps `bridge-1` and `bridge-2` apart, and a route apart from other notes.
        let trigger = format!("preferred_{}_route", route.replace(['-', '.'], "_"));
        let placed = self.place(Proposed {
            run_id: run_id.to_string(),
            project_id: None,
            game_id: Some(game_id.clone()),
            target_hash: None,
            kind: RecordKind::Fact,
            origin: Origin::Decision,
            topic: Some(Topic::Tooling),
            slot: Some(ROUTE_SLOT.to_string()),
            trigger,
            action: route.to_string(),
            why: (!reason.is_empty()).then_some(reason),
            paths: vec![],
            check: None,
            evidence: vec![],
        })?;
        // Merged games can bring a route each. The one just chosen is the only one left.
        for other in self.route_records(&game_id)? {
            if other.id != placed.id() {
                self.supersede(
                    other.id,
                    placed.id(),
                    &format!("run {run_id} chose the route {route}"),
                )?;
            }
        }
        Ok(placed)
    }

    /// The preferred route of a game, or None when no run has chosen one.
    pub fn route_for_game(&self, game_id: &str) -> Result<Option<PreferredRoute>, MemoryError> {
        let Some(record) = self.route_records(game_id)?.into_iter().next() else {
            return Ok(None);
        };
        Ok(Some(PreferredRoute {
            record_id: record.id.0,
            route: record.body.note,
            reason: record.body.meta.why,
            run_id: record.body.evidence.iter().rev().find_map(|e| match e {
                Evidence::Run(run) => Some(run.clone()),
                _ => None,
            }),
            updated_at: record
                .updated_at
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64),
        }))
    }

    /// Live records in a game's route slot, newest first.
    fn route_records(&self, game_id: &str) -> Result<Vec<MemoryRecord>, MemoryError> {
        let mut records = self.records_for_game(game_id, false)?;
        records.retain(|record| {
            record.body.meta.slot.as_deref() == Some(ROUTE_SLOT)
                && matches!(record.body.scope, Scope::Game(_))
        });
        Ok(records)
    }
}

/// The unified read model over `memory.db` target tables and `binary.db`.
pub struct TargetMemory<'a> {
    store: &'a SqliteStore,
    db: Option<BinaryDb>,
    db_path: Option<PathBuf>,
    db_error: Option<String>,
}

impl<'a> TargetMemory<'a> {
    /// Opens the read model. A missing `binary.db` is normal and yields an empty source.
    pub fn new(store: &'a SqliteStore, binary_db_path: Option<&Path>) -> Self {
        let db_path = binary_db_path.map(Path::to_path_buf);
        let mut db_error = None;
        let db = match db_path.as_deref() {
            Some(path) => match path.try_exists() {
                Ok(true) => BinaryDb::open(path)
                    .map_err(|e| db_error = Some(e.to_string()))
                    .ok(),
                Ok(false) => None,
                Err(error) => {
                    db_error = Some(error.to_string());
                    None
                }
            },
            None => None,
        };
        Self {
            store,
            db,
            db_path,
            db_error,
        }
    }

    /// Uses an already opened binary DB, for tests.
    pub fn with_db(store: &'a SqliteStore, db: BinaryDb) -> Self {
        Self {
            store,
            db: Some(db),
            db_path: None,
            db_error: None,
        }
    }

    fn check_db(&self) -> Result<(), MemoryError> {
        match &self.db_error {
            Some(error) => Err(MemoryError::Backend(format!(
                "could not open binary DB{}: {error}",
                self.db_path
                    .as_deref()
                    .map(|p| format!(" {}", p.display()))
                    .unwrap_or_default()
            ))),
            None => Ok(()),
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
        self.check_db()?;
        let game_id = self.store.game_for_target(target_hash)?.map(|g| g.id);
        let is_current = self
            .store
            .game_targets_for_hash(target_hash)?
            .is_none_or(|(_, current)| current);
        self.facts_for_target_as(target_hash, game_id, is_current)
    }

    fn facts_for_target_as(
        &self,
        target_hash: &str,
        game_id: Option<String>,
        is_current: bool,
    ) -> Result<Vec<TargetFact>, MemoryError> {
        self.check_db()?;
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
                    .then_with(|| fa.stale.cmp(&fb.stale))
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
        self.crashes_for_targets(game_id, &targets)
    }

    fn crashes_for_targets(
        &self,
        game_id: &str,
        targets: &[GameTarget],
    ) -> Result<Vec<TargetCrash>, MemoryError> {
        let mut out = Vec::new();
        for target in targets {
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
        let profile = self
            .store
            .game_profile(game_id)?
            .ok_or_else(|| MemoryError::Backend(format!("no game has the id `{game_id}`")))?;
        let game_id = profile.id.clone();
        let targets = self.store.game_targets(&game_id)?;
        let records = self.store.records_for_game(&game_id, false)?;
        Ok(Self::recipe_from_records(&profile, &targets, &records))
    }

    fn recipe_from_records(
        profile: &GameProfile,
        targets: &[GameTarget],
        records: &[MemoryRecord],
    ) -> GameRecipe {
        let mut recipe = GameRecipe {
            mode: profile.preferred_mode.clone(),
            target_hash: preferred_current_target(targets).map(|target| target.target_hash.clone()),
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
        recipe
    }

    /// Per-game summary for the game list.
    pub fn games(&self) -> Result<Vec<GameSummary>, MemoryError> {
        self.check_db()?;
        let profiles = self.store.games()?;
        let mut out = Vec::with_capacity(profiles.len());
        for profile in profiles {
            let targets = self.store.game_targets(&profile.id)?;
            let current = preferred_current_target(&targets).cloned();
            let mut facts = 0usize;
            let mut offsets = 0usize;
            let mut signatures = 0usize;
            let mut stale_facts = 0usize;
            for target in &targets {
                for fact in self.facts_for_target_as(
                    &target.target_hash,
                    Some(profile.id.clone()),
                    target.is_current,
                )? {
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
            let crashes = self.crashes_for_targets(&profile.id, &targets)?;
            let open_crashes = crashes
                .iter()
                .filter(|c| matches!(c.fix_status.as_str(), "open" | "diagnosed"))
                .count();
            let records = self.store.records_for_game(&profile.id, false)?;
            let recipe = Self::recipe_from_records(&profile, &targets, &records);
            let recipes = [recipe.build, recipe.launch, recipe.verify, recipe.menu]
                .into_iter()
                .flatten()
                .count();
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

    fn load_game(&self, game_id: &str) -> Result<Option<LoadedGame>, MemoryError> {
        self.check_db()?;
        let Some(profile) = self.store.game_profile(game_id)? else {
            return Ok(None);
        };
        let game_id = profile.id.clone();
        let targets = self.store.game_targets(&game_id)?;
        let mut facts = Vec::new();
        for target in &targets {
            facts.extend(self.facts_for_target_as(
                &target.target_hash,
                Some(game_id.clone()),
                target.is_current,
            )?);
        }
        let crashes = self.crashes_for_targets(&game_id, &targets)?;
        let records = self.store.records_for_game(&game_id, false)?;
        let recipe = Self::recipe_from_records(&profile, &targets, &records);
        Ok(Some(LoadedGame {
            profile,
            targets,
            facts,
            crashes,
            recipe,
            records,
        }))
    }

    /// Everything known about one game. `budget` caps the included brief preview.
    pub fn game(&self, game_id: &str, budget: usize) -> Result<Option<GameDetail>, MemoryError> {
        let Some(loaded) = self.load_game(game_id)? else {
            return Ok(None);
        };
        let stale_facts = loaded
            .facts
            .iter()
            .filter(|fact| {
                fact.stale
                    || loaded
                        .targets
                        .iter()
                        .find(|target| target.target_hash == fact.target_hash)
                        .is_some_and(|target| !target.is_current)
            })
            .count();
        let stale_targets = loaded.targets.iter().filter(|t| !t.is_current).count();
        let brief = self.render_game_brief(&loaded, None, None, None, budget)?;
        Ok(Some(GameDetail {
            profile: loaded.profile,
            stale_targets,
            targets: loaded.targets,
            facts: loaded.facts,
            crashes: loaded.crashes,
            recipe: loaded.recipe,
            records: loaded.records,
            brief,
            stale_facts,
        }))
    }

    /// Renders the compact deterministic game brief within `budget` tokens. It covers the
    /// current build of every module. `target_hash` is the module in use: it is named in
    /// the header and goes first among equals, but hides nothing.
    ///
    /// The same request over unchanged databases is answered from a process wide cache.
    pub fn game_brief(
        &self,
        game_id: &str,
        target_hash: Option<&str>,
        goal: Option<&str>,
        mode: Option<&str>,
        budget: usize,
    ) -> Result<GameBrief, MemoryError> {
        self.game_brief_from(
            &brief_cache::SHARED,
            game_id,
            target_hash,
            goal,
            mode,
            budget,
        )
    }

    pub(crate) fn game_brief_from(
        &self,
        cache: &BriefCache,
        game_id: &str,
        target_hash: Option<&str>,
        goal: Option<&str>,
        mode: Option<&str>,
        budget: usize,
    ) -> Result<GameBrief, MemoryError> {
        self.check_db()?;
        let key = self.brief_generations().map(|(memory, binary)| BriefKey {
            memory,
            binary,
            game_id: game_id.to_string(),
            target_hash: target_hash.map(str::to_string),
            goal: goal.map(str::to_string),
            mode: mode.map(str::to_string),
            budget,
        });
        if let Some(key) = &key
            && let Some(brief) = cache.get(key, Instant::now())
        {
            return Ok(brief);
        }
        let loaded = self
            .load_game(game_id)?
            .ok_or_else(|| MemoryError::Backend(format!("no game has the id `{game_id}`")))?;
        let brief = self.render_game_brief(&loaded, target_hash, goal, mode, budget)?;
        // A write during the load may be missing from this brief, so it is not kept.
        if let Some(key) = key
            && self.brief_generations() == Some((key.memory, key.binary))
        {
            cache.put(key, brief.clone(), Instant::now());
        }
        Ok(brief)
    }

    /// The content of both databases, or None when either cannot be told.
    fn brief_generations(&self) -> Option<(Generation, Option<Generation>)> {
        let memory = brief_cache::generation(&self.store.conn, brief_cache::MEMORY_TABLES)?;
        let binary = match &self.db {
            Some(db) => Some(brief_cache::generation(
                db.conn(),
                brief_cache::BINARY_TABLES,
            )?),
            None => None,
        };
        Some((memory, binary))
    }

    fn render_game_brief(
        &self,
        loaded: &LoadedGame,
        target_hash: Option<&str>,
        goal: Option<&str>,
        mode: Option<&str>,
        budget: usize,
    ) -> Result<GameBrief, MemoryError> {
        let profile = &loaded.profile;
        let targets = &loaded.targets;
        let selected = target_hash
            .map(str::to_string)
            .or_else(|| preferred_current_target(targets).map(|t| t.target_hash.clone()));
        let modules = modules_in_view(targets, selected.as_deref());
        let module_of = |hash: &str| modules.iter().find(|t| t.target_hash == hash).copied();
        let open_crashes: Vec<(&TargetCrash, &GameTarget)> = loaded
            .crashes
            .iter()
            .filter(|crash| is_open_crash(&crash.fix_status))
            .filter_map(|crash| Some((crash, module_of(crash.target_hash.as_deref()?)?)))
            .collect();

        let focus = FactQuery::new(goal.unwrap_or_default());
        let facts = loaded
            .facts
            .iter()
            .filter(|fact| !fact.outranked && fact.status != "refuted")
            .filter_map(|fact| {
                let target = module_of(&fact.target_hash)?;
                Some(BriefFact {
                    fact,
                    target,
                    stale: fact.stale || !target.is_current,
                    relevance: focus.score(&fact.key, &fact.value, &[&target.module]),
                })
            })
            .collect();
        let facts = rank_for_brief(facts, selected.as_deref());

        let mut records: Vec<MemoryRecord> = loaded
            .records
            .iter()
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
            .cloned()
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
        let recipe = &loaded.recipe;

        let mut brief = GameBrief {
            game_id: profile.id.clone(),
            game: profile.name.clone(),
            target_hash: selected.clone(),
            limit: budget,
            ..Default::default()
        };
        if budget == 0 {
            brief.facts_omitted = facts
                .iter()
                .filter(|fact| !is_bulk_analysis_fact(&fact.fact.kind))
                .count();
            brief.crashes_omitted = open_crashes.len();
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

        // Confirmed current facts and those the goal names first: they are what the next
        // run needs most.
        let mut confirmed_section = SectionState::default();
        let mut other_section = SectionState::default();
        let mut stale_section = SectionState::default();
        for entry in &facts {
            if !entry.leads() {
                continue;
            }
            if confirmed_section.push("Facts:", &entry.line(), &mut text, &mut used, budget) {
                brief.facts_included += 1;
            } else if !is_bulk_analysis_fact(&entry.fact.kind) {
                brief.facts_omitted += 1;
            }
        }

        // Open crashes section.
        let mut crash_section = SectionState::default();
        for (crash, target) in &open_crashes {
            let mut line = format!(
                "crash {} {} x{} [{}]{}",
                crash.signature,
                crash.exception_name,
                crash.count,
                crash.fix_status,
                standing_label(target, false, false)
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

        // Remaining observed/inferred facts, then the stale ones.
        for entry in &facts {
            if entry.stale || entry.leads() {
                continue;
            }
            if other_section.push("Other facts:", &entry.line(), &mut text, &mut used, budget) {
                brief.facts_included += 1;
            } else if !is_bulk_analysis_fact(&entry.fact.kind) {
                brief.facts_omitted += 1;
            }
        }
        for entry in &facts {
            if !entry.stale {
                continue;
            }
            if stale_section.push("Stale facts:", &entry.line(), &mut text, &mut used, budget) {
                brief.facts_included += 1;
                brief.stale_included += 1;
            } else if !is_bulk_analysis_fact(&entry.fact.kind) {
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

    /// The targets a search covers. In a game that is every current module, plus a target
    /// in use that belongs to no game. Without one it is everything stored, except builds
    /// a newer one replaced.
    fn search_scope(
        &self,
        game_id: Option<&str>,
        target_hash: Option<&str>,
    ) -> Result<Vec<GameTarget>, MemoryError> {
        // A target no game holds, in the same form as the others.
        let loose = |hash: &str, path: &str| GameTarget {
            game_id: String::new(),
            target_hash: hash.to_string(),
            exe_path: path.to_string(),
            arch: None,
            size: 0,
            version_label: None,
            role: target_role(path).to_string(),
            module: module_name(path),
            is_current: true,
            first_seen: 0,
            last_seen: 0,
        };
        let owner = match (game_id, target_hash) {
            (None, Some(hash)) => self.store.game_for_target(hash)?.map(|game| game.id),
            (game, _) => game.map(str::to_string),
        };
        if owner.is_some() || target_hash.is_some() {
            let mut scope: Vec<GameTarget> = match &owner {
                Some(game) => modules_in_view(&self.store.game_targets(game)?, target_hash)
                    .into_iter()
                    .cloned()
                    .collect(),
                None => Vec::new(),
            };
            if let Some(hash) = target_hash
                && !scope.iter().any(|target| target.target_hash == hash)
                && self.store.game_target(hash)?.is_none()
            {
                let path = self.store.re_target(hash)?.map(|target| target.path);
                scope.push(loose(hash, path.as_deref().unwrap_or("unknown")));
            }
            return Ok(scope);
        }
        let mut paths: BTreeMap<String, String> = BTreeMap::new();
        if let Some(db) = &self.db {
            for binary in db.binaries().map_err(db_err)? {
                paths.insert(binary.binary_id, binary.path);
            }
        }
        for seen in self.store.re_all_targets()? {
            paths.insert(seen.target.hash, seen.target.path);
        }
        let mut scope = Vec::new();
        for (hash, path) in paths {
            match self.store.game_target(&hash)? {
                Some(target) if target.is_current => scope.push(target),
                Some(_) => {}
                None => scope.push(loose(&hash, &path)),
            }
        }
        Ok(scope)
    }

    /// Search lines about target facts and crashes, for `memory_search` and `memory search`,
    /// best first. In a game every current module is searched. `target_hash` is the module
    /// in use, which only breaks ties. Each line names the module and build it holds for
    /// and whether it is stale or contradicted.
    pub fn search_targets(
        &self,
        query: &str,
        game_id: Option<&str>,
        target_hash: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>, MemoryError> {
        self.check_db()?;
        let query = FactQuery::new(query);
        let mut hits: Vec<SearchHit> = Vec::new();
        for target in self.search_scope(game_id, target_hash)? {
            let hash = target.target_hash.as_str();
            let active = target_hash == Some(hash);
            for fact in self.facts_for_target_as(hash, None, target.is_current)? {
                if fact.outranked || fact.status == "refuted" {
                    continue;
                }
                let labels = [&fact.kind, &fact.status, &target.module].map(String::as_str);
                hits.push(SearchHit {
                    relevance: query.score(&fact.key, &fact.value, &labels),
                    status: rank_status(&fact.status),
                    stale: fact.stale || !target.is_current,
                    conflict: fact.conflict,
                    active,
                    updated_at: fact.updated_at,
                    line: format!(
                        "fact [{}] {} {} = {} ({}){}",
                        fact.status,
                        fact.kind,
                        fact.key,
                        clip_chars(&fact.value, 120),
                        fact.source,
                        standing_label(&target, fact.stale, fact.conflict)
                    ),
                });
            }
            for crash in self.store.re_crashes(Some(hash), None, 50)? {
                let cause = crash.root_cause.as_deref().unwrap_or("no cause recorded");
                let fix_status = crash.fix_status.as_str();
                hits.push(SearchHit {
                    relevance: query.score(
                        &crash.signature,
                        &format!("{} {cause}", crash.exception_name),
                        &["crash", fix_status, &target.module],
                    ),
                    status: u8::from(!is_open_crash(fix_status)),
                    stale: !target.is_current,
                    conflict: false,
                    active,
                    updated_at: crash.last_seen,
                    line: format!(
                        "crash [{fix_status}] {} {} x{}: {}{}",
                        crash.signature,
                        crash.exception_name,
                        crash.count,
                        clip_chars(cause, 100),
                        standing_label(&target, false, false)
                    ),
                });
            }
        }
        if !query.is_empty() {
            // One shared word is no answer when something else has most of the query.
            let best = hits.iter().map(|hit| hit.relevance.covered).max();
            let best = best.unwrap_or(0).max(1);
            hits.retain(|hit| hit.relevance.covered * 2 >= best && hit.relevance.covered > 0);
        }
        hits.sort_by(|a, b| {
            let rank = |hit: &SearchHit| {
                (
                    Reverse(hit.relevance),
                    hit.status,
                    hit.stale,
                    hit.conflict,
                    !hit.active,
                    Reverse(hit.updated_at),
                )
            };
            rank(a).cmp(&rank(b)).then_with(|| a.line.cmp(&b.line))
        });
        Ok(hits.into_iter().take(limit).map(|hit| hit.line).collect())
    }

    /// Targets in either database that are not linked to a game yet.
    pub fn unlinked_targets(&self) -> Result<Vec<UnlinkedTarget>, MemoryError> {
        self.check_db()?;
        let linked: std::collections::HashSet<String> =
            self.store.all_game_target_hashes()?.into_iter().collect();
        let mut out: Vec<UnlinkedTarget> = Vec::new();
        for seen in self.store.re_all_targets()? {
            if linked.contains(&seen.target.hash) {
                continue;
            }
            let facts = self.store.re_fact_count(&seen.target.hash)?;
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
