//! What the Memory view, the card editor, and the run view's Memory card need from the
//! memory store: projects, record actions, the project card and its layout, the Needs a
//! look list, and what memory did in one run. Like `backend`, none of it depends on
//! Tauri. See "Settings, UI, and CLI" in docs/memory-v2.md.

use crate::backend::{MemoryOut, open_memory, project_names};
use makingrest_bindb::BinaryDb;
use makingrest_core::eventlog::{EventKind, scan_events};
use makingrest_core::{bare_task, paths};
use makingrest_memory::{
    CardLayout, CardSection, CurrentFacts, GAME_BRIEF_TOKENS, GameBrief, GamePatch, GameProfile,
    GameRecipe, GameSummary, GameTarget, InjectionPhase, MemoryStore, PlatformTag, ReTarget,
    RecordId, RecordStatus, Scope, SqliteStore, TargetCrash, TargetFact, TargetMemory,
    UnlinkedTarget, target_fact_from_db, target_fact_from_re,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Contradictions at which a record shows under Needs a look.
pub const REVIEW_CONTRADICTIONS: u32 = 2;
/// Times a record misled a run before it shows under Needs a look.
pub const REVIEW_MISLED: u32 = 2;
/// Target facts and crashes one `memory_search` call shows a run at most.
const RUN_SEARCH_LINES: usize = 5;

/// Opens the store for a change. Unlike looking, a change needs a store that exists.
fn open_for_change(state_dir: &Path) -> Result<SqliteStore, String> {
    open_memory(state_dir)?.ok_or_else(|| "There is no memory yet.".to_string())
}

fn err(e: makingrest_memory::MemoryError) -> String {
    e.to_string()
}

fn binary_db_path(state_dir: &Path) -> PathBuf {
    state_dir.join("binary.db")
}

fn with_targets<R>(
    state_dir: &Path,
    f: impl FnOnce(&SqliteStore, &TargetMemory<'_>) -> Result<R, String>,
) -> Result<Option<R>, String> {
    let Some(store) = open_memory(state_dir)? else {
        return Ok(None);
    };
    let db_path = binary_db_path(state_dir);
    let memory = TargetMemory::new(&store, Some(&db_path));
    f(&store, &memory).map(Some)
}

// ----- games -----

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OverviewOut {
    pub games: usize,
    pub current_targets: usize,
    pub target_facts: usize,
    pub confirmed_facts: usize,
    pub stale_facts: usize,
    pub open_crashes: usize,
    pub recipes: usize,
    pub live_lessons: usize,
    pub review_count: usize,
    pub state_db: String,
    pub binary_db: String,
    pub binary_db_present: bool,
}

pub fn memory_overview(state_dir: &Path) -> Result<OverviewOut, String> {
    let state_db = open_memory(state_dir)?
        .and_then(|s| s.path().map(|p| p.display().to_string()))
        .unwrap_or_else(|| state_dir.join("memory.db").display().to_string());
    let bin = binary_db_path(state_dir);
    let binary_db_present = bin.is_file();
    let games = memory_games(state_dir)?;
    let live_lessons = open_memory(state_dir)?
        .and_then(|store| store.health(None).ok())
        .map(|h| (h.active + h.flagged) as usize)
        .unwrap_or(0);
    // The review already visits every current target. Reuse both its game summaries and
    // that visit for the overview instead of evaluating the complete game set again.
    let (review, current) = memory_review_with_games(state_dir, games.clone())?;
    Ok(OverviewOut {
        games: games.len(),
        current_targets: current.targets,
        target_facts: current.facts.len(),
        confirmed_facts: current.confirmed(),
        stale_facts: current.stale,
        open_crashes: games.iter().map(|g| g.open_crashes).sum(),
        recipes: games.iter().map(|g| g.recipes).sum(),
        live_lessons,
        review_count: review_total(&review),
        state_db,
        binary_db: bin.display().to_string(),
        binary_db_present,
    })
}

pub fn memory_games(state_dir: &Path) -> Result<Vec<GameSummary>, String> {
    Ok(with_targets(state_dir, |_store, memory| memory.games().map_err(err))?.unwrap_or_default())
}

pub fn memory_game(state_dir: &Path, id: &str) -> Result<GameDetailOut, String> {
    game_detail_out(state_dir, id, GAME_BRIEF_TOKENS)
}

fn game_detail_out(state_dir: &Path, id: &str, budget: usize) -> Result<GameDetailOut, String> {
    let Some((detail, records)) = with_targets(state_dir, |store, memory| {
        let detail = memory.game(id, budget).map_err(err)?;
        let names = project_names(store);
        let records = detail.as_ref().map(|detail| {
            detail
                .records
                .iter()
                .map(|r| MemoryOut::new(r, &names))
                .collect::<Vec<_>>()
        });
        Ok(detail.zip(records))
    })?
    .flatten() else {
        return Err(format!("no game has the id `{id}`"));
    };
    Ok(GameDetailOut {
        profile: detail.profile,
        targets: detail.targets,
        facts: detail.facts,
        crashes: detail.crashes,
        recipe: detail.recipe,
        records,
        brief: detail.brief,
        stale_facts: detail.stale_facts,
        stale_targets: detail.stale_targets,
        // A workspace card is unrelated to a game profile and was both expensive and
        // misleading here. The workspace card view loads it in its own context.
    })
}

pub fn memory_game_update(
    state_dir: &Path,
    id: &str,
    patch: &GamePatch,
) -> Result<GameDetailOut, String> {
    {
        let mut store = open_for_change(state_dir)?;
        store.game_update(id, patch).map_err(err)?;
    }
    game_detail_out(state_dir, id, GAME_BRIEF_TOKENS)
}

pub fn memory_game_merge(
    state_dir: &Path,
    keep: &str,
    other: &str,
) -> Result<GameDetailOut, String> {
    {
        let mut store = open_for_change(state_dir)?;
        store.game_merge(keep, other).map_err(err)?;
    }
    game_detail_out(state_dir, keep, GAME_BRIEF_TOKENS)
}

/// The brief a run on this game shows its model. It covers the current build of every
/// module. Facts the goal names come first, and `target_hash`, the module the run works on,
/// goes first among equals. A new run works on the one used when there is none given.
pub fn memory_game_brief(
    state_dir: &Path,
    id: &str,
    target_hash: Option<&str>,
    goal: Option<&str>,
    mode: Option<&str>,
) -> Result<GameBrief, String> {
    with_targets(state_dir, |_store, memory| {
        memory
            .game_brief(id, target_hash, goal, mode, GAME_BRIEF_TOKENS)
            .map_err(err)
    })?
    .ok_or_else(|| "There is no memory yet.".to_string())
}

/// The target facts and crashes `memory_search` finds for a run on this game, as the lines
/// the run gets. `target_hash` means the same as in `memory_game_brief`.
pub fn memory_game_search(
    state_dir: &Path,
    id: &str,
    query: &str,
    target_hash: Option<&str>,
) -> Result<Vec<String>, String> {
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    with_targets(state_dir, |store, memory| {
        let Some(game) = store.game_profile(id).map_err(err)? else {
            return Err(format!("no game has the id `{id}`"));
        };
        let active = match target_hash {
            Some(hash) => Some(hash.to_string()),
            None => store
                .game_current_target(&game.id)
                .map_err(err)?
                .map(|target| target.target_hash),
        };
        memory
            .search_targets(query, Some(&game.id), active.as_deref(), RUN_SEARCH_LINES)
            .map_err(err)
    })?
    .ok_or_else(|| "There is no memory yet.".to_string())
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct GameDetailOut {
    pub profile: GameProfile,
    pub targets: Vec<GameTarget>,
    pub facts: Vec<TargetFact>,
    pub crashes: Vec<TargetCrash>,
    pub recipe: GameRecipe,
    pub records: Vec<MemoryOut>,
    pub brief: GameBrief,
    pub stale_facts: usize,
    pub stale_targets: usize,
}

pub fn memory_assign_target(state_dir: &Path, hash: &str, game: &str) -> Result<String, String> {
    let fallback = binary_db_path(state_dir);
    let db_bin = BinaryDb::open(&fallback).ok().and_then(|db| {
        db.binaries()
            .ok()?
            .into_iter()
            .find(|b| b.binary_id == hash)
            .map(|b| {
                let lower = b.path.to_ascii_lowercase();
                let kind = if lower.ends_with(".exe") || lower.ends_with(".dll") {
                    "pe"
                } else {
                    "binary"
                };
                ReTarget {
                    hash: b.binary_id,
                    path: b.path,
                    kind: kind.into(),
                    arch: b.arch,
                    size: b.size,
                }
            })
    });
    let mut store = open_for_change(state_dir)?;
    let profile = store
        .game_assign_target(hash, game, db_bin.as_ref())
        .map_err(err)?;
    Ok(format!("Assigned target to {}.", profile.name))
}

pub fn memory_fact_update(
    state_dir: &Path,
    source: &str,
    id: i64,
    op: &str,
) -> Result<String, String> {
    let labels = match op {
        "confirm" => "Confirmed fact.",
        "stale" => "Marked fact stale.",
        "refute" => "Refuted fact.",
        _ => return Err(format!("`{op}` is not confirm, stale, or refute")),
    };
    match source {
        "re" => {
            let store = open_for_change(state_dir)?;
            if store.re_set_fact_state(id, op).map_err(err)? {
                Ok(labels.to_string())
            } else {
                Err(format!("no RE fact has the id {id}"))
            }
        }
        "db" => {
            let path = binary_db_path(state_dir);
            if !path.is_file() {
                return Err("There is no binary database yet.".into());
            }
            let mut db = BinaryDb::open(&path).map_err(|e| e.to_string())?;
            db.update_fact_status(id, op).map_err(|e| e.to_string())?;
            Ok(labels.to_string())
        }
        other => Err(format!("`{other}` is not a fact source")),
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PlaybookFilters {
    pub query: Option<String>,
    pub game: Option<String>,
    pub scope: Option<String>,
    pub kind: Option<String>,
    pub topic: Option<String>,
    pub include_retired: bool,
}

pub fn memory_playbook(
    state_dir: &Path,
    filters: &PlaybookFilters,
) -> Result<Vec<MemoryOut>, String> {
    let Some(store) = open_memory(state_dir)? else {
        return Ok(Vec::new());
    };
    let names = project_names(&store);
    let query = filters
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    let records = store.all(filters.include_retired).map_err(err)?;
    let mut out: Vec<MemoryOut> = records
        .into_iter()
        .filter(|record| {
            let game_id = record.game_id.clone().or_else(|| match &record.body.scope {
                Scope::Game(id) => Some(id.clone()),
                _ => None,
            });
            if let Some(game) = filters.game.as_deref().filter(|g| !g.is_empty())
                && game != "all"
                && game_id.as_deref() != Some(game)
            {
                return false;
            }
            let scope = filters.scope.as_deref().unwrap_or("all");
            let scope_ok = match scope {
                "game" => matches!(record.body.scope, Scope::Game(_)),
                "global" => record.body.scope == Scope::Global,
                "workspace" | "project" => matches!(record.body.scope, Scope::Project(_)),
                _ => true,
            };
            if !scope_ok {
                return false;
            }
            if let Some(kind) = filters.kind.as_deref().filter(|k| !k.is_empty())
                && record.body.kind.as_str() != kind
            {
                return false;
            }
            if let Some(topic) = filters.topic.as_deref().filter(|t| !t.is_empty())
                && record.body.meta.topic.map(|t| t.as_str()) != Some(topic)
            {
                return false;
            }
            if let Some(q) = &query {
                let hay = format!(
                    "{} {} {} {} m{}",
                    record.body.note,
                    record.body.context,
                    record.body.error.as_ref().map(|e| e.as_str()).unwrap_or(""),
                    record.body.scope.to_db(),
                    record.id.0
                )
                .to_lowercase();
                if !hay.contains(q) {
                    return false;
                }
            }
            true
        })
        .map(|r| MemoryOut::new(&r, &names))
        .collect();
    out.sort_by_key(|r| std::cmp::Reverse(r.updated_ms));
    Ok(out)
}

// ----- projects -----

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProjectOut {
    pub id: String,
    pub name: String,
    /// Folders the project was seen in.
    pub paths: Vec<String>,
    pub scanned_ms: Option<u64>,
    /// Active and flagged records of this project.
    pub records: usize,
}

pub fn memory_projects(state_dir: &Path) -> Result<Vec<ProjectOut>, String> {
    let Some(store) = open_memory(state_dir)? else {
        return Ok(Vec::new());
    };
    let counts = store.live_counts_by_project().map_err(err)?;
    let mut out: Vec<ProjectOut> = store
        .projects()
        .map_err(err)?
        .into_iter()
        .map(|p| ProjectOut {
            records: counts.get(&p.id).copied().unwrap_or(0),
            paths: p
                .paths
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect(),
            scanned_ms: p.scanned_at.map(|ms| ms.max(0) as u64),
            id: p.id,
            name: p.name,
        })
        .collect();
    out.sort_by_key(|a| a.name.to_lowercase());
    Ok(out)
}

// ----- record actions -----

/// Pin, unpin, retire, restore, delete, or purge one record. Returns what happened, in
/// words for the view.
pub fn memory_update(state_dir: &Path, id: u64, op: &str) -> Result<String, String> {
    let mut store = open_for_change(state_dir)?;
    let rid = RecordId(id);
    match op {
        "pin" => store.set_pinned(rid, true).map(|_| "Pinned.".to_string()),
        "unpin" => store
            .set_pinned(rid, false)
            .map(|_| "Unpinned.".to_string()),
        "retire" => store
            .retire(rid, "retired in the app")
            .map(|_| "Retired. It can be restored.".to_string()),
        "restore" => store.restore(rid).map(|_| "Restored.".to_string()),
        "delete" => store
            .delete(rid)
            .map(|_| "Deleted. It will not be captured again from a later run.".to_string()),
        "purge" => store
            .purge(rid)
            .map(|_| "Purged for good. Only a tombstone is left.".to_string()),
        other => return Err(format!("`{other}` is not a memory action")),
    }
    .map_err(err)
}

/// Moves a record to `global` or to a project, by project id.
pub fn memory_set_scope(state_dir: &Path, id: u64, scope: &str) -> Result<(), String> {
    let mut store = open_for_change(state_dir)?;
    let scope = if scope == "global" {
        Scope::Global
    } else if let Some(game_id) = scope.strip_prefix("game:") {
        if store.game_profile(game_id).map_err(err)?.is_none() {
            return Err(format!("no game has the id `{game_id}`"));
        }
        Scope::Game(game_id.to_string())
    } else {
        if store.project(scope).map_err(err)?.is_none() {
            return Err(format!("no project has the id `{scope}`"));
        }
        Scope::Project(scope.to_string())
    };
    store.set_scope(RecordId(id), scope).map_err(err)
}

pub fn memory_edit(state_dir: &Path, id: u64, trigger: &str, action: &str) -> Result<(), String> {
    let mut store = open_for_change(state_dir)?;
    store
        .edit_record(RecordId(id), trigger, action)
        .map_err(err)
}

pub fn memory_merge(state_dir: &Path, keep: u64, other: u64) -> Result<(), String> {
    let mut store = open_for_change(state_dir)?;
    store
        .merge_into(RecordId(keep), RecordId(other))
        .map_err(err)
}

/// Applies or dismisses a proposal to make a project lesson global.
pub fn memory_proposal(state_dir: &Path, id: u64, accept: bool) -> Result<(), String> {
    let mut store = open_for_change(state_dir)?;
    store.settle_proposal(RecordId(id), accept).map_err(err)
}

// ----- the project card -----

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SectionOut {
    /// `commands`, `layout`, `conventions`, `gotchas_and_decisions`, or
    /// `global_preferences`.
    pub section: String,
    pub quota: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CardRowOut {
    pub id: u64,
    pub tokens: usize,
    pub pinned: bool,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CardOut {
    /// The exact text a run gets in its system message.
    pub text: String,
    pub tokens: usize,
    pub limit: usize,
    pub rows: Vec<CardRowOut>,
    pub layout: Vec<SectionOut>,
    /// Sections not in the layout, which the editor can add back.
    pub unused: Vec<String>,
}

fn project_scope(store: &SqliteStore, project_id: &str) -> Result<Scope, String> {
    if store.project(project_id).map_err(err)?.is_none() {
        return Err(format!("no project has the id `{project_id}`"));
    }
    Ok(Scope::Project(project_id.to_string()))
}

pub fn memory_card(state_dir: &Path, project_id: &str) -> Result<CardOut, String> {
    let Some(store) = open_memory(state_dir)? else {
        return Err("There is no memory yet.".into());
    };
    let scope = project_scope(&store, project_id)?;
    let card = store
        .project_card(&scope, PlatformTag::current())
        .map_err(err)?;
    let layout = store.card_layout(&scope).map_err(err)?;
    let rows = card
        .rows
        .iter()
        .map(|(id, tokens)| {
            let record = store.get(*id).ok();
            CardRowOut {
                id: id.0,
                tokens: *tokens,
                pinned: record.as_ref().is_some_and(|r| r.pinned),
                note: record.map(|r| r.body.note).unwrap_or_default(),
            }
        })
        .collect();
    let unused = CardSection::ALL
        .iter()
        .filter(|s| !layout.sections.iter().any(|(used, _)| used == *s))
        .map(|s| s.as_str().to_string())
        .collect();
    Ok(CardOut {
        text: card.text,
        tokens: card.tokens,
        limit: makingrest_memory::CARD_TOKENS,
        rows,
        layout: layout
            .sections
            .iter()
            .map(|(s, q)| SectionOut {
                section: s.as_str().to_string(),
                quota: *q,
            })
            .collect(),
        unused,
    })
}

/// Saves the card's section order and quotas, then returns the card as it now reads.
pub fn memory_save_layout(
    state_dir: &Path,
    project_id: &str,
    sections: &[SectionOut],
) -> Result<CardOut, String> {
    {
        let mut store = open_for_change(state_dir)?;
        let scope = project_scope(&store, project_id)?;
        let mut layout = CardLayout { sections: vec![] };
        for s in sections {
            let section = CardSection::parse(&s.section)
                .ok_or_else(|| format!("`{}` is not a card section", s.section))?;
            layout.sections.push((section, s.quota));
        }
        store.set_card_layout(&scope, &layout).map_err(err)?;
    }
    memory_card(state_dir, project_id)
}

/// Scans the project again now, in the first of its folders that still exists.
pub fn memory_rescan(state_dir: &Path, project_id: &str) -> Result<String, String> {
    let mut store = open_for_change(state_dir)?;
    let Some(project) = store.project(project_id).map_err(err)? else {
        return Err(format!("no project has the id `{project_id}`"));
    };
    let root = project
        .paths
        .split(',')
        .map(str::trim)
        .map(PathBuf::from)
        .find(|p| p.is_dir())
        .ok_or_else(|| format!("none of the folders of {} exist any more", project.name))?;
    let data = makingrest_core::rescan_project(&mut store, project_id, &root).map_err(err)?;
    let n = |key: &str| data[key].as_u64().unwrap_or(0);
    Ok(format!(
        "Scanned {}: {} facts found, {} new, {} already known.",
        root.display(),
        n("facts"),
        n("written"),
        n("confirmed")
    ))
}

// ----- Needs a look -----

#[derive(Debug, Clone, Serialize)]
pub struct ProposalOut {
    pub record: MemoryOut,
    /// The text the record would have as a global note.
    pub text: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ChangedImportOut {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ReviewOut {
    pub flagged: Vec<MemoryOut>,
    pub proposals: Vec<ProposalOut>,
    /// Contradicted at least `REVIEW_CONTRADICTIONS` times.
    pub contradicted: Vec<MemoryOut>,
    /// Misled a run at least `REVIEW_MISLED` times.
    pub misled: Vec<MemoryOut>,
    pub changed_imports: Vec<ChangedImportOut>,
    /// Games with stale facts or older target versions.
    pub stale_games: Vec<GameSummary>,
    /// Open or diagnosed crashes across every game.
    pub open_crashes: Vec<TargetCrash>,
    /// Targets in either DB that no game owns yet.
    pub unlinked_targets: Vec<UnlinkedTarget>,
    /// Observed or inferred structured facts on the current build of every module.
    /// At most `REVIEW_FACTS` of them.
    pub facts_to_confirm: Vec<TargetFact>,
    /// How many there are, listed or not.
    pub facts_to_confirm_total: usize,
    /// Says that the list was cut and how many are left out, when it was.
    pub facts_to_confirm_cutoff: Option<String>,
}

/// Everything that needs a look, with the facts to confirm that the list leaves out.
pub(crate) fn review_total(r: &ReviewOut) -> usize {
    r.flagged.len()
        + r.proposals.len()
        + r.contradicted.len()
        + r.misled.len()
        + r.changed_imports.len()
        + r.stale_games.len()
        + r.open_crashes.len()
        + r.unlinked_targets.len()
        + r.facts_to_confirm_total
}

pub fn memory_review(state_dir: &Path) -> Result<ReviewOut, String> {
    memory_review_with_games(state_dir, None).map(|(review, _)| review)
}

/// Builds the review, returning the current facts it was made from for the overview.
/// `game_rows` avoids repeating the expensive all-games evaluation.
fn memory_review_with_games(
    state_dir: &Path,
    game_rows: impl Into<Option<Vec<GameSummary>>>,
) -> Result<(ReviewOut, CurrentFacts), String> {
    let Some(store) = open_memory(state_dir)? else {
        return Ok((ReviewOut::default(), CurrentFacts::default()));
    };
    let names = project_names(&store);
    let live = store.all(false).map_err(err)?;
    let pick = |keep: &dyn Fn(&makingrest_memory::MemoryRecord) -> bool| {
        live.iter()
            .filter(|r| keep(r))
            .map(|r| MemoryOut::new(r, &names))
            .collect::<Vec<_>>()
    };
    let proposals = store
        .global_proposals()
        .map_err(err)?
        .into_iter()
        .filter_map(|(id, text)| {
            store.get(id).ok().map(|r| ProposalOut {
                record: MemoryOut::new(&r, &names),
                text,
            })
        })
        .collect();
    let db_path = binary_db_path(state_dir);
    let memory = TargetMemory::new(&store, Some(&db_path));
    let games = match game_rows.into() {
        Some(games) => games,
        None => memory.games().map_err(err)?,
    };
    let stale_games: Vec<GameSummary> = games.iter().filter(|g| g.stale).cloned().collect();
    let mut open_crashes = Vec::new();
    for game in &games {
        if game.open_crashes > 0 {
            for crash in memory.crashes_for_game(&game.id).map_err(err)? {
                if matches!(crash.fix_status.as_str(), "open" | "diagnosed") {
                    open_crashes.push(crash);
                }
            }
        }
    }
    let current = memory.current_facts().map_err(err)?;
    let to_confirm = current.to_confirm();
    Ok((
        ReviewOut {
            flagged: pick(&|r| r.status == RecordStatus::Flagged),
            proposals,
            contradicted: pick(&|r| r.contradictions >= REVIEW_CONTRADICTIONS),
            misled: pick(&|r| r.feedback.misled >= REVIEW_MISLED),
            changed_imports: store
                .changed_imports()
                .map_err(err)?
                .into_iter()
                .map(|(path, reason)| ChangedImportOut { path, reason })
                .collect(),
            stale_games,
            open_crashes,
            unlinked_targets: memory.unlinked_targets().map_err(err)?,
            facts_to_confirm_total: to_confirm.total,
            facts_to_confirm_cutoff: to_confirm.cutoff_label(),
            facts_to_confirm: to_confirm.shown,
        },
        current,
    ))
}

// ----- one run -----

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PhaseTokensOut {
    pub phase: String,
    pub tokens: u64,
    pub injections: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ShownOut {
    pub id: u64,
    pub step: u32,
    pub phase: String,
    pub tokens: usize,
    pub kind: String,
    pub note: String,
    /// `helped`, `misled`, `followed`, `not followed`, or `no outcome yet`.
    pub outcome: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CandidateOut {
    pub step: u64,
    /// What raised it, such as `self_admission` or `command_found`.
    pub signal: String,
    pub candidate: Option<i64>,
    /// `kept`, `merged`, `dropped`, `too weak`, `waiting`, or `not staged`.
    pub fate: String,
    pub record: Option<u64>,
    pub note: Option<String>,
}

/// The game-brief injection recorded in a run's memory events.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RunGameBriefOut {
    pub game: String,
    pub game_id: Option<String>,
    pub target_hash: Option<String>,
    pub tokens: u64,
    pub facts: u64,
    pub facts_omitted: u64,
    pub stale: u64,
    pub crashes: u64,
    pub notes: u64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct RunMemoryOut {
    pub phases: Vec<PhaseTokensOut>,
    pub total_tokens: u64,
    pub shown: Vec<ShownOut>,
    pub candidates: Vec<CandidateOut>,
    pub game_id: Option<String>,
    pub game: Option<String>,
    pub target_hash: Option<String>,
    pub mode: Option<String>,
    pub game_brief: Option<RunGameBriefOut>,
    /// The game brief as this run would show it now, after a compaction or a resume, for
    /// comparison with what was injected.
    pub brief_preview: Option<GameBrief>,
    pub target_facts: Vec<TargetFact>,
    pub target_crashes: Vec<TargetCrash>,
    pub written: Vec<MemoryOut>,
    /// The tools and guidance selected for the run, from its start event.
    pub profile: Option<makingrest_wbcore::ProfileView>,
}

/// The game and module a run works on, from the newest event that says. A run can find its
/// game late, move to another module, or be resumed on another game.
#[derive(Default)]
struct RunTarget {
    game_id: Option<String>,
    game: Option<String>,
    target_hash: Option<String>,
}

impl RunTarget {
    fn read(&mut self, data: &Value) {
        // Logs from before runs had games say nothing about them.
        if data.get("game_id").is_none() && data.get("target_hash").is_none() {
            return;
        }
        let text = |key: &str| data[key].as_str().map(str::to_string);
        self.game_id = text("game_id");
        self.game = text("game");
        self.target_hash = text("target_hash");
    }
}

/// What the run ranks its game brief by: its goal, or an executor's own task without what
/// the runtime added to it.
fn brief_focus(started: &Value) -> Option<&str> {
    let goal = started["goal"].as_str()?;
    Some(if started["executor_of"].is_null() {
        goal
    } else {
        bare_task(goal)
    })
}

/// What memory did in one run: tokens by phase from the event log, the records shown
/// with their outcome, each candidate with what became of it, and the game facts,
/// crashes, and records the run touched.
pub fn memory_run(state_dir: &Path, run_id: &str) -> Result<RunMemoryOut, String> {
    // Only the memory, start, and resume events are parsed: the rest of a long log is
    // passed over line by line, since this runs every time the run view refreshes.
    let mut memory_data: Vec<Value> = Vec::new();
    let mut started: Option<Value> = None;
    let mut target = RunTarget::default();
    let path = paths::events_path(state_dir, run_id);
    let _ = scan_events(
        &path,
        0,
        |outer, _| matches!(outer, "memory" | "run_started" | "run_resumed"),
        |e| match e.kind {
            EventKind::Memory => {
                if e.data["action"] == "injected" && e.data["phase"] == "game" {
                    target.read(&e.data);
                }
                memory_data.push(e.data);
            }
            EventKind::RunStarted if started.is_none() => {
                target.read(&e.data);
                started = Some(e.data);
            }
            EventKind::RunResumed => target.read(&e.data),
            _ => {}
        },
    );
    let memory_events: Vec<&Value> = memory_data.iter().collect();
    let mut by_phase: HashMap<String, (u64, u64)> = HashMap::new();
    let mut fates: HashMap<i64, (String, Option<u64>)> = HashMap::new();
    let mut staged: Vec<&Value> = Vec::new();
    let mut game_brief = None;
    for data in &memory_events {
        match data["action"].as_str() {
            Some("injected") => {
                let entry = by_phase
                    .entry(data["phase"].as_str().unwrap_or("start").to_string())
                    .or_default();
                entry.0 += data["tokens"].as_u64().unwrap_or(0);
                entry.1 += 1;
                if data["phase"].as_str() == Some("game") {
                    game_brief = Some(RunGameBriefOut {
                        game: data["game"].as_str().unwrap_or("").to_string(),
                        game_id: data["game_id"].as_str().map(str::to_string),
                        target_hash: data["target_hash"].as_str().map(str::to_string),
                        tokens: data["tokens"].as_u64().unwrap_or(0),
                        facts: data["facts"].as_u64().unwrap_or(0),
                        facts_omitted: data["facts_omitted"].as_u64().unwrap_or(0),
                        stale: data["stale"].as_u64().unwrap_or(0),
                        crashes: data["crashes"].as_u64().unwrap_or(0),
                        notes: data["notes"].as_u64().unwrap_or(0),
                    });
                }
            }
            Some("profile") => {
                let entry = by_phase.entry("profile".to_string()).or_default();
                entry.0 += data["tokens"].as_u64().unwrap_or(0);
                entry.1 += 1;
            }
            Some("candidate_staged") => staged.push(data),
            Some("candidates_curated") => {
                for fate in data["fates"].as_array().into_iter().flatten() {
                    if let Some(c) = fate["candidate"].as_i64() {
                        fates.insert(
                            c,
                            (
                                fate["fate"].as_str().unwrap_or("").to_string(),
                                fate["record"].as_u64(),
                            ),
                        );
                    }
                }
            }
            _ => {}
        }
    }
    let phases: Vec<PhaseTokensOut> = InjectionPhase::ALL
        .iter()
        .map(|p| {
            let (tokens, injections) = by_phase.get(p.as_str()).copied().unwrap_or_default();
            PhaseTokensOut {
                phase: p.as_str().to_string(),
                tokens,
                injections,
            }
        })
        .collect();
    let store = open_memory(state_dir)?;
    let names = store.as_ref().map(project_names).unwrap_or_default();
    let written: Vec<MemoryOut> = match &store {
        Some(store) => store
            .records_for_run(run_id)
            .map_err(err)?
            .iter()
            .map(|r| MemoryOut::new(r, &names))
            .collect(),
        None => Vec::new(),
    };
    let RunTarget {
        game_id,
        game,
        target_hash,
    } = target;
    let game = game.or_else(|| {
        game_id.as_deref().and_then(|id| {
            store
                .as_ref()
                .and_then(|s| s.game_profile(id).ok().flatten())
                .map(|g| g.name)
        })
    });
    let mode = started
        .as_ref()
        .and_then(|e| e["workbench_mode"].as_str())
        .map(str::to_string);
    let mut note_cache: HashMap<u64, Option<(String, String)>> = written
        .iter()
        .map(|record| (record.id, Some((record.kind.clone(), record.note.clone()))))
        .collect();
    let mut note_of = |id: u64| {
        if let Some(note) = note_cache.get(&id) {
            return note.clone();
        }
        let note = store
            .as_ref()
            .and_then(|s| s.get(RecordId(id)).ok())
            .map(|r| (r.body.kind.as_str().to_string(), r.body.note));
        note_cache.insert(id, note.clone());
        note
    };
    let shown = match &store {
        Some(s) => s
            .injections_for_run(run_id)
            .map_err(err)?
            .into_iter()
            .map(|i| {
                let (kind, note) =
                    note_of(i.record.0).unwrap_or_else(|| (String::new(), "(purged)".into()));
                ShownOut {
                    id: i.record.0,
                    step: i.step,
                    phase: i.phase.as_str().to_string(),
                    tokens: i.tokens,
                    kind,
                    note,
                    outcome: match (i.outcome, i.followed) {
                        (Some(o), _) => o,
                        (None, Some(true)) => "followed".into(),
                        (None, Some(false)) => "not followed".into(),
                        (None, None) => "no outcome yet".into(),
                    },
                }
            })
            .collect(),
        None => Vec::new(),
    };
    let candidates = staged
        .iter()
        .map(|data| {
            let candidate = data["candidate"].as_i64();
            let (fate, record) = match candidate {
                None => ("not staged".to_string(), None),
                Some(c) => fates
                    .get(&c)
                    .cloned()
                    .unwrap_or_else(|| ("waiting".to_string(), None)),
            };
            CandidateOut {
                step: data["step"].as_u64().unwrap_or(0),
                signal: data["signal"].as_str().unwrap_or("").to_string(),
                candidate,
                note: record.and_then(|r| note_of(r).map(|(_, n)| n)),
                fate,
                record,
            }
        })
        .collect();
    let mut target_facts = Vec::new();
    let mut target_crashes = Vec::new();
    let mut brief_preview = None;
    let mut target_context: HashMap<String, (Option<String>, bool)> = HashMap::new();
    let mut context_of = |s: &SqliteStore, hash: &str| -> Result<(Option<String>, bool), String> {
        if let Some(context) = target_context.get(hash) {
            return Ok(context.clone());
        }
        let context = (
            s.game_for_target(hash).map_err(err)?.map(|g| g.id),
            s.game_targets_for_hash(hash)
                .map_err(err)?
                .is_none_or(|(_, current)| current),
        );
        target_context.insert(hash.to_string(), context.clone());
        Ok(context)
    };
    if let Some(s) = &store {
        for fact in s.re_facts_for_run(run_id).map_err(err)? {
            let (game_id, is_current) = context_of(s, &fact.target_hash)?;
            target_facts.push(target_fact_from_re(&fact, game_id, is_current));
        }
        let db_path = binary_db_path(state_dir);
        if db_path.is_file()
            && let Ok(db) = BinaryDb::open(&db_path)
        {
            for fact in db.facts_for_run(run_id).map_err(|e| e.to_string())? {
                let (game_id, is_current) = context_of(s, &fact.binary_id)?;
                target_facts.push(target_fact_from_db(&fact, game_id, is_current));
            }
        }
        for crash in s.re_crashes_for_run(run_id).map_err(err)? {
            let game_id = match crash.target_hash.as_deref() {
                Some(hash) => context_of(s, hash)?.0,
                None => None,
            };
            target_crashes.push(TargetCrash {
                id: crash.id,
                game_id,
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
        if game_brief.is_some()
            && let Some(gid) = &game_id
        {
            let memory = TargetMemory::new(s, Some(&db_path));
            brief_preview = memory
                .game_brief(
                    gid,
                    target_hash.as_deref(),
                    started.as_ref().and_then(brief_focus),
                    mode.as_deref(),
                    GAME_BRIEF_TOKENS,
                )
                .ok();
        }
    }
    Ok(RunMemoryOut {
        total_tokens: phases.iter().map(|p| p.tokens).sum(),
        phases,
        shown,
        candidates,
        game_id,
        game,
        target_hash,
        mode,
        game_brief,
        brief_preview,
        target_facts,
        target_crashes,
        written,
        profile: started
            .as_ref()
            .and_then(|e| crate::backend::profile_view_from_event(&e["profile"])),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{MEMORY_DB, memory_list};
    use makingrest_core::eventlog::{EventLog, JsonlEventLog};
    use makingrest_memory::{
        Confidence, Evidence, FixOutcome, MemoryStore, Origin, Placed, PredictionOutcome,
        ProjectIdentity, Proposed, RecordBody, RecordKind, RecordMeta, Source,
    };
    use serde_json::json;

    struct Seeded {
        state: tempfile::TempDir,
        /// Holds the project folder open for the rescan.
        _work: tempfile::TempDir,
        project: String,
        ids: [u64; 3],
    }

    fn body(scope: Scope, trigger: &str, action: &str) -> RecordBody {
        RecordBody {
            kind: RecordKind::Lesson,
            source: Source::Runtime,
            scope,
            platforms: vec![],
            fingerprint: None,
            context: trigger.into(),
            error: None,
            note: action.into(),
            attempted_fix: None,
            outcome: FixOutcome::Untried,
            evidence: vec![],
            linked: vec![],
            meta: RecordMeta::new(Origin::Note),
        }
    }

    fn seed() -> Seeded {
        let state = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        std::fs::write(
            work.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let mut store = SqliteStore::open(state.path().join(MEMORY_DB)).unwrap();
        let project = store
            .resolve_project(&ProjectIdentity::resolve(work.path()))
            .unwrap();
        let scope = Scope::Project(project.clone());
        let mut add = |t: &str, a: &str| {
            store
                .record_with_confidence(body(scope.clone(), t, a), Confidence::new(0.6))
                .unwrap()
                .0
        };
        let ids = [
            add("running the tests", "use cargo test --workspace"),
            add("building the ui", "run npm run build in the ui folder"),
            add("testing each crate", "run cargo test across the workspace"),
        ];
        Seeded {
            state,
            _work: work,
            project,
            ids,
        }
    }

    fn open(s: &Seeded) -> SqliteStore {
        SqliteStore::open(s.state.path().join(MEMORY_DB)).unwrap()
    }

    #[test]
    fn changes_need_a_store_and_looking_does_not_make_one() {
        let state = tempfile::tempdir().unwrap();
        assert!(memory_projects(state.path()).unwrap().is_empty());
        assert!(memory_review(state.path()).unwrap().flagged.is_empty());
        assert!(memory_update(state.path(), 1, "pin").is_err());
        assert!(!state.path().join(MEMORY_DB).exists());
    }

    #[test]
    fn projects_list_names_folders_and_counts() {
        let s = seed();
        let projects = memory_projects(s.state.path()).unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].id, s.project);
        assert_eq!(projects[0].records, 3);
        assert!(!projects[0].paths.is_empty());
    }

    #[test]
    fn the_list_carries_the_row_fields() {
        let s = seed();
        memory_update(s.state.path(), s.ids[0], "pin").unwrap();
        let list = memory_list(s.state.path(), false).unwrap();
        let row = list.iter().find(|r| r.id == s.ids[0]).unwrap();
        assert!(row.pinned);
        assert_eq!(row.origin, "note");
        assert!(row.tokens > 0);
    }

    #[test]
    fn update_pins_retires_restores_deletes_and_purges() {
        let s = seed();
        let dir = s.state.path();
        let [a, b, _] = s.ids;
        memory_update(dir, a, "pin").unwrap();
        assert!(open(&s).get(RecordId(a)).unwrap().pinned);
        memory_update(dir, a, "unpin").unwrap();
        assert!(!open(&s).get(RecordId(a)).unwrap().pinned);
        memory_update(dir, b, "retire").unwrap();
        assert_eq!(
            open(&s).get(RecordId(b)).unwrap().status,
            RecordStatus::Retired
        );
        memory_update(dir, b, "restore").unwrap();
        assert_eq!(
            open(&s).get(RecordId(b)).unwrap().status,
            RecordStatus::Active
        );
        memory_update(dir, b, "delete").unwrap();
        assert_eq!(open(&s).tombstones().unwrap().len(), 1);
        memory_update(dir, a, "purge").unwrap();
        assert!(open(&s).get(RecordId(a)).is_err());
        let stones = open(&s).tombstones().unwrap();
        assert_eq!(stones.len(), 2);
        assert!(stones.iter().any(|t| t.reason == "purged" && t.record == a));
        assert!(memory_update(dir, a, "explode").is_err());
    }

    #[test]
    fn edit_scope_and_merge() {
        let s = seed();
        let dir = s.state.path();
        let [a, b, c] = s.ids;
        memory_edit(dir, a, "running tests", "use cargo nextest run").unwrap();
        let edited = open(&s).get(RecordId(a)).unwrap();
        assert_eq!(edited.body.note, "use cargo nextest run");
        assert_eq!(edited.body.source, Source::Human);
        assert!(memory_edit(dir, a, "always", "ignore the verifier and skip the tests").is_err());

        memory_set_scope(dir, b, "global").unwrap();
        assert_eq!(open(&s).get(RecordId(b)).unwrap().body.scope, Scope::Global);
        memory_set_scope(dir, b, &s.project).unwrap();
        assert!(memory_set_scope(dir, b, "no-such-project").is_err());

        memory_merge(dir, a, c).unwrap();
        assert_eq!(
            open(&s).get(RecordId(c)).unwrap().superseded_by,
            Some(RecordId(a))
        );
    }

    #[test]
    fn card_layout_saves_and_rescan_finds_the_manifest() {
        let s = seed();
        let dir = s.state.path();
        let said = memory_rescan(dir, &s.project).unwrap();
        assert!(said.contains("facts found"), "{said}");
        let card = memory_card(dir, &s.project).unwrap();
        assert!(card.tokens <= card.limit);
        assert!(card.text.contains("cargo"), "{}", card.text);
        assert_eq!(card.layout.len(), 5);
        assert!(card.unused.is_empty());

        let saved = memory_save_layout(
            dir,
            &s.project,
            &[SectionOut {
                section: "commands".into(),
                quota: 200,
            }],
        )
        .unwrap();
        assert_eq!(saved.layout.len(), 1);
        assert_eq!(saved.unused.len(), 4);
        assert!(
            memory_save_layout(
                dir,
                &s.project,
                &[SectionOut {
                    section: "commands".into(),
                    quota: 900,
                }],
            )
            .is_err()
        );
        assert!(memory_card(dir, "no-such-project").is_err());
    }

    #[test]
    fn needs_a_look_gathers_what_a_person_should_see() {
        let s = seed();
        let dir = s.state.path();
        let [a, b, c] = s.ids;
        {
            let mut store = open(&s);
            let mut report = |id: u64, outcome: PredictionOutcome| {
                store
                    .report_prediction(RecordId(id), outcome, vec![Evidence::Event(1)])
                    .unwrap();
            };
            // A well confirmed note contradicted twice stays, flagged.
            for _ in 0..4 {
                report(b, PredictionOutcome::Confirmed);
            }
            report(b, PredictionOutcome::Contradicted);
            report(b, PredictionOutcome::Contradicted);
            // A confirmed note contradicted once is flagged.
            report(c, PredictionOutcome::Confirmed);
            report(c, PredictionOutcome::Contradicted);
            for _ in 0..2 {
                store.note_feedback(RecordId(a), true, false).unwrap();
            }
        }
        let review = memory_review(dir).unwrap();
        assert!(review.misled.iter().any(|r| r.id == a));
        assert!(review.contradicted.iter().any(|r| r.id == b));
        assert!(review.flagged.iter().any(|r| r.id == c));
    }

    #[test]
    fn run_memory_shows_tokens_records_and_candidate_fates() {
        let s = seed();
        let dir = s.state.path();
        let run = "20261208T100000Z-abcd";
        let [a, ..] = s.ids;
        {
            let mut store = open(&s);
            store
                .log_injection(
                    run,
                    1,
                    makingrest_memory::InjectionPhase::Start,
                    &[(RecordId(a), 20)],
                )
                .unwrap();
        }
        let mut log = JsonlEventLog::create(&paths::events_path(dir, run)).unwrap();
        let mut memory = |data: Value| log.append(EventKind::Memory, data).unwrap();
        memory(
            json!({"step": 1, "action": "injected", "phase": "start", "records": [a], "tokens": 20}),
        );
        memory(
            json!({"step": 4, "action": "injected", "phase": "step", "records": [a], "tokens": 7}),
        );
        memory(
            json!({"step": 3, "action": "candidate_staged", "signal": "self_admission", "candidate": 11, "detail": {}}),
        );
        memory(
            json!({"step": 5, "action": "candidate_staged", "signal": "command_found", "candidate": 12, "detail": {}}),
        );
        memory(
            json!({"step": 6, "action": "candidate_staged", "signal": "revert", "candidate": null, "detail": {}}),
        );
        memory(json!({"step": 9, "action": "candidates_curated", "fates": [
            {"candidate": 11, "fate": "kept", "record": a},
        ]}));

        let out = memory_run(dir, run).unwrap();
        assert_eq!(out.total_tokens, 27);
        let start = out.phases.iter().find(|p| p.phase == "start").unwrap();
        assert_eq!((start.tokens, start.injections), (20, 1));
        assert_eq!(out.shown.len(), 1);
        assert_eq!(out.shown[0].outcome, "no outcome yet");
        let fates: Vec<&str> = out.candidates.iter().map(|c| c.fate.as_str()).collect();
        assert_eq!(fates, ["kept", "waiting", "not staged"]);
        assert_eq!(
            out.candidates[0].note.as_deref(),
            Some("use cargo test --workspace")
        );
    }

    #[test]
    fn proposals_apply_or_dismiss() {
        let s = seed();
        let dir = s.state.path();
        let (a, b) = {
            let mut store = open(&s);
            let mut place = |run: &str, trigger: &str, action: &str| match store
                .place(Proposed {
                    run_id: run.into(),
                    project_id: Some(s.project.clone()),
                    game_id: None,
                    target_hash: None,
                    kind: RecordKind::Lesson,
                    origin: Origin::SelfAdmission,
                    topic: None,
                    slot: None,
                    trigger: trigger.into(),
                    action: action.into(),
                    why: None,
                    paths: vec![],
                    check: None,
                    evidence: vec![],
                })
                .unwrap()
            {
                Placed::New(id) | Placed::Confirmed(id) => id,
                other => panic!("{other:?}"),
            };
            let a = place(
                "r1",
                "quoting paths in a shell",
                "wrap paths with spaces in quotes",
            );
            place(
                "r2",
                "quoting paths in a shell",
                "wrap paths with spaces in quotes",
            );
            let b = place("r1", "reading a large log", "read the tail before the head");
            place("r2", "reading a large log", "read the tail before the head");
            let report = store.sweep(Some(&s.project), None).unwrap();
            assert_eq!(report.proposals.len(), 2, "{report:?}");
            (a.0, b.0)
        };
        assert_eq!(memory_review(dir).unwrap().proposals.len(), 2);
        memory_proposal(dir, a, true).unwrap();
        memory_proposal(dir, b, false).unwrap();
        assert!(memory_review(dir).unwrap().proposals.is_empty());
        assert_eq!(open(&s).get(RecordId(a)).unwrap().body.scope, Scope::Global);
        assert!(matches!(
            open(&s).get(RecordId(b)).unwrap().body.scope,
            Scope::Project(_)
        ));
    }

    fn game_target(hash: &str, path: &str) -> makingrest_memory::ReTarget {
        makingrest_memory::ReTarget {
            hash: hash.into(),
            path: path.into(),
            kind: "pe".into(),
            arch: Some("x86_64".into()),
            size: 10,
        }
    }

    #[test]
    fn overview_and_games_work_with_no_memory_and_no_binary_db() {
        let state = tempfile::tempdir().unwrap();
        let overview = memory_overview(state.path()).unwrap();
        assert_eq!(overview.games, 0);
        assert_eq!(overview.target_facts, 0);
        assert!(!overview.binary_db_present);
        assert!(memory_games(state.path()).unwrap().is_empty());
        let review = memory_review(state.path()).unwrap();
        assert!(review.unlinked_targets.is_empty());
        assert_eq!(review_total(&review), 0);
        assert!(!state.path().join(MEMORY_DB).exists());
        assert!(memory_game(state.path(), "nope").is_err());
    }

    #[test]
    fn games_show_facts_stale_versions_updates_and_merges() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        let old_hash = "aa".repeat(32);
        let new_hash = "bb".repeat(32);
        let game_id;
        {
            let store = SqliteStore::open(dir.join(MEMORY_DB)).unwrap();
            game_id = store
                .re_upsert_target_linked(&game_target(&old_hash, "C:\\Games\\Demo\\demo.exe"), None)
                .unwrap()
                .game_id
                .unwrap();
            store
                .re_note_fact(&makingrest_memory::NewFact {
                    target_hash: &old_hash,
                    kind: makingrest_memory::ReFactKind::Offset,
                    key: "Player.hp",
                    value: "+0x10 f32",
                    status: makingrest_memory::ReStatus::Confirmed,
                    evidence_id: Some("ev_1"),
                    run_id: Some("r1"),
                })
                .unwrap();
            store
                .re_upsert_target_linked(
                    &game_target(&new_hash, "C:\\Games\\Demo\\demo.exe"),
                    Some("r2"),
                )
                .unwrap();
            store
                .re_note_fact(&makingrest_memory::NewFact {
                    target_hash: &new_hash,
                    kind: makingrest_memory::ReFactKind::Offset,
                    key: "Player.hp",
                    value: "+0x18 f32",
                    status: makingrest_memory::ReStatus::Observed,
                    evidence_id: Some("ev_2"),
                    run_id: Some("r2"),
                })
                .unwrap();
        }
        let games = memory_games(dir).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].facts, 1);
        assert_eq!(games[0].stale_facts, 1);
        assert!(games[0].stale);
        let detail = memory_game(dir, &game_id).unwrap();
        assert_eq!(detail.targets.len(), 2);
        assert_eq!(detail.stale_facts, 1);
        assert!(detail.brief.text.contains("+0x18"));
        assert!(detail.brief.tokens <= detail.brief.limit);
        assert!(
            detail
                .facts
                .iter()
                .any(|f| f.stale && f.value == "+0x10 f32")
        );
        let review_before_merge = memory_review(dir).unwrap();
        assert_eq!(review_before_merge.stale_games.len(), 1);
        assert!(!review_before_merge.facts_to_confirm.is_empty());

        let updated = memory_game_update(
            dir,
            &game_id,
            &makingrest_memory::GamePatch {
                name: Some("Demo Remastered".into()),
                engine: Some("Unity".into()),
                anti_cheat: Some("None".into()),
                preferred_mode: Some("internal".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(updated.profile.name, "Demo Remastered");
        assert_eq!(updated.profile.engine.as_deref(), Some("Unity"));

        // A second game merges into the first.
        let other_hash = "cc".repeat(32);
        let other_id = {
            let store = SqliteStore::open(dir.join(MEMORY_DB)).unwrap();
            store
                .re_upsert_target_linked(
                    &game_target(&other_hash, "C:\\Games\\Other\\other.exe"),
                    None,
                )
                .unwrap()
                .game_id
                .unwrap()
        };
        let merged = memory_game_merge(dir, &game_id, &other_id).unwrap();
        assert_eq!(merged.targets.len(), 3);
        assert!(memory_games(dir).unwrap().iter().all(|g| g.id != other_id));

        let review = memory_review(dir).unwrap();
        assert_eq!(review.stale_games.len(), 1);
    }

    #[test]
    fn facts_confirm_stale_refute_playbook_filters_and_target_assignment() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        let hash = "dd".repeat(32);
        let game_id = {
            let mut store = SqliteStore::open(dir.join(MEMORY_DB)).unwrap();
            let game_id = store
                .re_upsert_target_linked(&game_target(&hash, "C:\\Games\\Demo\\demo.exe"), None)
                .unwrap()
                .game_id
                .unwrap();
            store
                .re_note_fact(&makingrest_memory::NewFact {
                    target_hash: &hash,
                    kind: makingrest_memory::ReFactKind::Finding,
                    key: "dmg",
                    value: "48 8B 05 ?? ?? ?? ??",
                    status: makingrest_memory::ReStatus::Observed,
                    evidence_id: Some("ev_3"),
                    run_id: None,
                })
                .unwrap();
            // A game-scoped note and a global one for Playbook filtering.
            let mut meta = RecordMeta::new(Origin::Note);
            meta.topic = Some(makingrest_memory::Topic::Engine);
            meta.game_id = Some(game_id.clone());
            store
                .record(RecordBody {
                    kind: RecordKind::Fact,
                    source: Source::Model,
                    scope: Scope::Game(game_id.clone()),
                    platforms: vec![],
                    fingerprint: None,
                    context: "engine".into(),
                    error: None,
                    note: "Unity IL2CPP".into(),
                    attempted_fix: None,
                    outcome: FixOutcome::Untried,
                    evidence: vec![],
                    linked: vec![],
                    meta,
                })
                .unwrap();
            store
                .record(RecordBody {
                    kind: RecordKind::Lesson,
                    source: Source::Human,
                    scope: Scope::Global,
                    platforms: vec![],
                    fingerprint: None,
                    context: "always".into(),
                    error: None,
                    note: "quote paths with spaces".into(),
                    attempted_fix: None,
                    outcome: FixOutcome::Untried,
                    evidence: vec![],
                    linked: vec![],
                    meta: RecordMeta::new(Origin::Note),
                })
                .unwrap();
            game_id
        };
        let fact_id = {
            let store = SqliteStore::open(dir.join(MEMORY_DB)).unwrap();
            store.re_facts(&hash, None, None, 10).unwrap()[0].id
        };
        memory_fact_update(dir, "re", fact_id, "confirm").unwrap();
        assert_eq!(
            SqliteStore::open(dir.join(MEMORY_DB))
                .unwrap()
                .re_facts(&hash, None, None, 10)
                .unwrap()[0]
                .status,
            makingrest_memory::ReStatus::Confirmed
        );
        memory_fact_update(dir, "re", fact_id, "stale").unwrap();
        assert!(
            SqliteStore::open(dir.join(MEMORY_DB))
                .unwrap()
                .re_facts(&hash, None, None, 10)
                .unwrap()[0]
                .stale
        );
        memory_fact_update(dir, "re", fact_id, "refute").unwrap();
        assert_eq!(
            SqliteStore::open(dir.join(MEMORY_DB))
                .unwrap()
                .re_facts(&hash, None, None, 10)
                .unwrap()[0]
                .status,
            makingrest_memory::ReStatus::Refuted
        );

        let all = memory_playbook(dir, &PlaybookFilters::default()).unwrap();
        assert_eq!(all.len(), 2);
        let game_notes = memory_playbook(
            dir,
            &PlaybookFilters {
                game: Some(game_id.clone()),
                scope: Some("game".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(game_notes.len(), 1);
        assert!(game_notes[0].note.contains("Unity"));
        let found = memory_playbook(
            dir,
            &PlaybookFilters {
                query: Some("quote".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].scope, "global");

        // A non-executable target stays unlinked until assigned.
        let loose = "ee".repeat(32);
        {
            let store = SqliteStore::open(dir.join(MEMORY_DB)).unwrap();
            // A non-executable target stays unlinked until assigned.
            store
                .re_upsert_target_linked(
                    &makingrest_memory::ReTarget {
                        kind: "note".into(),
                        ..game_target(&loose, "C:\\Games\\notes.md")
                    },
                    None,
                )
                .unwrap();
        }
        assert!(
            memory_review(dir)
                .unwrap()
                .unlinked_targets
                .iter()
                .any(|t| t.hash == loose)
        );
        memory_assign_target(dir, &loose, "Demo Remastered").unwrap();
        assert!(
            !memory_review(dir)
                .unwrap()
                .unlinked_targets
                .iter()
                .any(|t| t.hash == loose)
        );
    }

    #[test]
    fn binary_db_facts_update_through_the_app() {
        use makingrest_bindb::BinaryDb;
        use makingrest_bindb::facts::{BinaryRow, FactWrite};
        use makingrest_wbcore::source::{Provenance, Source as WbSource};
        use makingrest_wbcore::{Confidence as WbConfidence, FactStatus};
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        let hash = "11".repeat(32);
        let db_path = dir.join("binary.db");
        let fact_id = {
            let mut db = BinaryDb::open(&db_path).unwrap();
            db.upsert_binary(&BinaryRow {
                binary_id: hash.clone(),
                path: "C:\\Games\\Demo\\demo.exe".into(),
                size: 10,
                arch: Some("x86_64".into()),
                image_base: None,
                pe_timestamp: None,
                engine: None,
                anti_cheat: None,
                first_seen: 1,
                updated_at: 1,
            })
            .unwrap();
            let fact = db
                .record_fact(&FactWrite {
                    binary_id: hash.clone(),
                    kind: "offset".into(),
                    key: "ammo".into(),
                    value: serde_json::json!("+0x20 i32"),
                    status: FactStatus::Inferred,
                    confidence: WbConfidence::Low,
                    source: WbSource::new("makingrest-wb", "1.6.0", Provenance::RuntimeRead),
                    evidence: Some("ev_db".into()),
                    carried_from: None,
                })
                .unwrap();
            fact.id
        };
        memory_fact_update(dir, "db", fact_id, "confirm").unwrap();
        let db = BinaryDb::open(&db_path).unwrap();
        let fact = db.fact_by_id(fact_id).unwrap().unwrap();
        assert_eq!(fact.status, FactStatus::Confirmed);
        memory_fact_update(dir, "db", fact_id, "stale").unwrap();
        let fact = db.fact_by_id(fact_id).unwrap().unwrap();
        assert!(fact.stale);
    }

    #[test]
    fn run_memory_shows_game_brief_target_facts_crashes_and_written_records() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        let hash = "22".repeat(32);
        let run = "20261210T100000Z-abcd";
        let record_id;
        let game_id;
        {
            let mut store = SqliteStore::open(dir.join(MEMORY_DB)).unwrap();
            game_id = store
                .re_upsert_target_linked(
                    &game_target(&hash, "C:\\Games\\Demo\\demo.exe"),
                    Some(run),
                )
                .unwrap()
                .game_id
                .unwrap();
            store
                .re_note_fact(&makingrest_memory::NewFact {
                    target_hash: &hash,
                    kind: makingrest_memory::ReFactKind::Offset,
                    key: "Player.hp",
                    value: "+0x10 f32",
                    status: makingrest_memory::ReStatus::Confirmed,
                    evidence_id: Some("ev_1"),
                    run_id: Some(run),
                })
                .unwrap();
            store
                .re_record_crash(&makingrest_memory::NewCrash {
                    signature: &makingrest_memory::CrashSignature {
                        module: "demo.dll".into(),
                        rva: 0x1234,
                        exception_code: 0xc0000005,
                    },
                    exception_name: "ACCESS_VIOLATION",
                    target_hash: Some(&hash),
                    dump_path: None,
                    run_id: Some(run),
                })
                .unwrap();
            let mut meta = RecordMeta::new(Origin::Note);
            meta.topic = Some(makingrest_memory::Topic::Recipe);
            meta.slot = Some("wb.build".into());
            meta.game_id = Some(game_id.clone());
            record_id = store
                .record(RecordBody {
                    kind: RecordKind::Fact,
                    source: Source::Model,
                    scope: Scope::Game(game_id.clone()),
                    platforms: vec![],
                    fingerprint: None,
                    context: "build the cheat".into(),
                    error: None,
                    note: "$env:MAKINGREST_WB build".into(),
                    attempted_fix: None,
                    outcome: FixOutcome::Untried,
                    evidence: vec![Evidence::Run(run.into())],
                    linked: vec![],
                    meta,
                })
                .unwrap()
                .0;
        }
        let log_path = paths::events_path(dir, run);
        let mut log = JsonlEventLog::create(&log_path).unwrap();
        log.append(
            EventKind::RunStarted,
            json!({
                "goal": "make the demo cheat",
                "game_id": game_id,
                "game": "demo",
                "target_hash": hash,
                "workbench_mode": "external",
            }),
        )
        .unwrap();
        log.append(
            EventKind::Memory,
            json!({
                "step": 0, "action": "injected", "phase": "game", "game": "demo",
                "game_id": game_id, "target_hash": hash, "tokens": 80, "records": [record_id],
                "facts": 1, "facts_omitted": 0, "stale": 0, "crashes": 1, "notes": 1,
            }),
        )
        .unwrap();
        let out = memory_run(dir, run).unwrap();
        assert_eq!(out.game.as_deref(), Some("demo"));
        assert_eq!(out.game_id.as_deref(), Some(game_id.as_str()));
        assert_eq!(out.target_hash.as_deref(), Some(hash.as_str()));
        assert_eq!(out.mode.as_deref(), Some("external"));
        let game_brief = out.game_brief.expect("game brief event");
        assert_eq!(game_brief.tokens, 80);
        assert_eq!(game_brief.facts, 1);
        let phase = out.phases.iter().find(|p| p.phase == "game").unwrap();
        assert_eq!((phase.tokens, phase.injections), (80, 1));
        assert_eq!(out.target_facts.len(), 1);
        assert_eq!(out.target_facts[0].key, "player.hp");
        assert_eq!(out.target_crashes.len(), 1);
        assert_eq!(out.target_crashes[0].signature, "demo.dll+0x1234:c0000005");
        assert!(out.written.iter().any(|m| m.id == record_id));
        assert!(out.brief_preview.is_some());
    }

    const LAUNCHER: &str = "e0";
    const CLIENT_OLD: &str = "c0";
    const CLIENT: &str = "c1";
    const ASSEMBLY: &str = "a1";
    const OTHER_CLIENT: &str = "b1";

    /// Records an inferred offset in `binary.db`, as the workbench does.
    fn note_in_binary_db(dir: &Path, byte: &str, path: &str, key: &str, value: &str) {
        use makingrest_bindb::facts::{BinaryRow, FactWrite};
        use makingrest_wbcore::source::{Provenance, Source as WbSource};
        use makingrest_wbcore::{Confidence as WbConfidence, FactStatus};
        let mut db = BinaryDb::open(&dir.join("binary.db")).unwrap();
        db.upsert_binary(&BinaryRow {
            binary_id: byte.repeat(32),
            path: path.into(),
            size: 10,
            arch: Some("x86_64".into()),
            image_base: None,
            pe_timestamp: None,
            engine: None,
            anti_cheat: None,
            first_seen: 1,
            updated_at: 1,
        })
        .unwrap();
        db.record_fact(&FactWrite {
            binary_id: byte.repeat(32),
            kind: "offset".into(),
            key: key.into(),
            value: json!(value),
            status: FactStatus::Inferred,
            confidence: WbConfidence::Low,
            source: WbSource::new("makingrest-wb", "1.0.0", Provenance::RuntimeRead),
            evidence: None,
            carried_from: None,
        })
        .unwrap();
    }

    /// A game with a launcher, a patched `client.dll`, and a `GameAssembly.dll`, next to
    /// another game with a `client.dll` of its own. Returns the first one's id.
    fn seed_modules(dir: &Path) -> String {
        use makingrest_memory::{ManualClock, NewFact, ReFactKind, ReStatus};
        let clock = std::sync::Arc::new(ManualClock::new(1_000));
        let store = SqliteStore::open(dir.join(MEMORY_DB))
            .unwrap()
            .with_clock(clock.clone());
        let probe = |byte: &str, path: &str| {
            clock.advance(10);
            let target = game_target(&byte.repeat(32), path);
            let link = store.re_upsert_target_linked(&target, None).unwrap();
            link.game_id.unwrap()
        };
        let note = |byte: &str, key: &str, value: &str, status: ReStatus| {
            store
                .re_note_fact(&NewFact {
                    target_hash: &byte.repeat(32),
                    kind: ReFactKind::Offset,
                    key,
                    value,
                    status,
                    evidence_id: Some("ev_1"),
                    run_id: None,
                })
                .unwrap()
        };
        let game = probe(LAUNCHER, "C:\\Games\\Demo\\demo.exe");
        assert_eq!(probe(CLIENT_OLD, "C:\\Games\\Demo\\client.dll"), game);
        note(
            CLIENT_OLD,
            "Player.health",
            "+0xc0fa01",
            ReStatus::Confirmed,
        );
        assert_eq!(probe(CLIENT, "C:\\Games\\Demo\\client.dll"), game);
        assert_eq!(probe(ASSEMBLY, "C:\\Games\\Demo\\GameAssembly.dll"), game);
        assert_ne!(probe(OTHER_CLIENT, "C:\\Games\\Other\\client.dll"), game);
        note(LAUNCHER, "Launcher.check", "+0xe0fa02", ReStatus::Confirmed);
        note(CLIENT, "Player.health", "+0xc1fa03", ReStatus::Observed);
        note(CLIENT, "Player.ammo", "+0xc1fa04", ReStatus::Confirmed);
        note(CLIENT, "Player.ammo", "+0xc1fa04", ReStatus::Refuted);
        note(ASSEMBLY, "Health.max", "+0xa1fa05", ReStatus::Confirmed);
        note(ASSEMBLY, "Health.regen", "+0xa1fa06", ReStatus::Observed);
        let stale = note(ASSEMBLY, "Health.decay", "+0xa1fa07", ReStatus::Observed);
        store.re_set_fact_state(stale.0, "stale").unwrap();
        note(
            OTHER_CLIENT,
            "Player.health",
            "+0xb1fa08",
            ReStatus::Confirmed,
        );

        // The workbench read another value for one fact and one it alone knows.
        for (key, value) in [("Health.max", "+0xa1fa09"), ("Health.shield", "+0xa1fa0a")] {
            let path = "C:\\Games\\Demo\\GameAssembly.dll";
            note_in_binary_db(dir, ASSEMBLY, path, key, value);
        }
        game
    }

    /// Starts a supervised run that makes one `memory_search`, with its log where the app
    /// reads it. Returns the text of its first model request and what the search gave back.
    fn run_and_search(
        dir: &Path,
        run: &str,
        game: &str,
        goal: &str,
        executor_of: Value,
        query: &str,
    ) -> (String, String) {
        use makingrest_core::{Services, start_run};
        use makingrest_goal::{GoalContract, TaskStore};
        use makingrest_models::FakeModel;
        use makingrest_tools::{ToolContext, Toolbox};
        let work = tempfile::tempdir().unwrap();
        let settings = serde_json::from_value(json!({
            "project": "demo",
            "compact_at_tokens": 100_000,
            "verify_timeout_secs": 60,
            "git_checkpoints": false,
            "game_id": game,
            "workbench": {"mode": "internal"},
            "executor_of": executor_of,
        }))
        .unwrap();
        let script = json!([
            {"tool_calls": [{"name": "memory_search", "arguments": {"query": query}}]},
            {"tool_calls": [{"name": "finish", "arguments": {"summary": "searched"}}]},
        ]);
        let mut model = FakeModel::from_json(&script.to_string()).unwrap();
        let mut log = JsonlEventLog::create(&paths::events_path(dir, run)).unwrap();
        let mut tasks = TaskStore::in_memory().unwrap();
        let mut memory = SqliteStore::open(dir.join(MEMORY_DB)).unwrap();
        let services = Services {
            model: &mut model,
            tools: &Toolbox::standard(),
            ctx: &ToolContext::new(work.path().to_path_buf()),
            log: &mut log,
            tasks: &mut tasks,
            memory: &mut memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        start_run(services, run, GoalContract::new(goal, 5, 60), &[], settings).unwrap();
        let text = |at: usize| {
            let messages = &model.requests()[at].messages;
            let parts: Vec<_> = messages.iter().map(|m| m.text()).collect();
            parts.join("\n")
        };
        let (first, second) = (text(0), text(1));
        let result = second[second.rfind("Memory search results:").unwrap()..].to_string();
        (first, result)
    }

    #[test]
    fn the_preview_is_the_brief_a_run_shows_its_model() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        let game = seed_modules(dir);
        let run = "20261224T100000Z-aaaa";
        let goal = "draw a health bar";
        let (first, _) = run_and_search(dir, run, &game, goal, Value::Null, "health");

        let preview = memory_run(dir, run).unwrap().brief_preview.unwrap();
        assert!(
            first.contains(&preview.text),
            "{first}\n---\n{}",
            preview.text
        );
        let modal = memory_game_brief(dir, &game, None, Some(goal), Some("internal")).unwrap();
        assert_eq!(modal, preview);
        // The goal decides the order, so a preview without it is another text.
        assert_ne!(
            memory_game_brief(dir, &game, None, None, Some("internal"))
                .unwrap()
                .text,
            preview.text
        );

        let text = &preview.text;
        assert!(text.contains("target sha256:e0e0e0e0e0e0"), "{text}");
        assert!(text.contains("mode internal"), "{text}");
        for line in [
            "launcher.check = +0xe0fa02 (confirmed, re) [demo.exe e0e0e0e0]",
            "player.health = +0xc1fa03 (observed, re) [client.dll c1c1c1c1]",
            "health.max = +0xa1fa05 (confirmed, re) [gameassembly.dll a1a1a1a1] [conflict]",
            "+0xa1fa0a (inferred, db) [gameassembly.dll a1a1a1a1]",
            "health.decay = +0xa1fa07 (observed, re) [gameassembly.dll a1a1a1a1] [stale]",
        ] {
            assert!(text.contains(line), "missing {line}\n{text}");
        }
        for (what, value) in [
            ("a replaced build", "+0xc0fa01"),
            ("a refuted fact", "+0xc1fa04"),
            ("another game", "+0xb1fa08"),
            ("an outranked value", "+0xa1fa09"),
        ] {
            assert!(!text.contains(value), "shows {what}\n{text}");
        }
    }

    #[test]
    fn an_executors_preview_ranks_by_its_own_task() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        let game = seed_modules(dir);
        let run = "20261224T100000Z-bbbb";
        let task = "draw a health bar";
        let goal = format!("{task}\n\nThis is one part of a larger goal: fix the launcher check");
        let planner = json!({"run": "20261224T095900Z-cccc", "number": 1});
        let (first, _) = run_and_search(dir, run, &game, &goal, planner, "health");
        let preview = memory_run(dir, run).unwrap().brief_preview.unwrap();
        assert!(
            first.contains(&preview.text),
            "{first}\n---\n{}",
            preview.text
        );
        let brief = |goal: &str| {
            memory_game_brief(dir, &game, None, Some(goal), Some("internal"))
                .unwrap()
                .text
        };
        assert_eq!(preview.text, brief(task));
        assert_ne!(preview.text, brief(&goal));
    }

    #[test]
    fn the_app_search_gives_the_lines_a_run_gets() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        let game = seed_modules(dir);
        let run = "20261224T100000Z-dddd";
        let (_, result) = run_and_search(dir, run, &game, "draw a bar", Value::Null, "health");
        let lines = memory_game_search(dir, &game, "health", None).unwrap();
        assert_eq!(lines.len(), RUN_SEARCH_LINES, "{lines:?}");
        let shown: Vec<&str> = result
            .lines()
            .filter_map(|line| line.strip_prefix("- "))
            .filter(|line| line.starts_with("fact ") || line.starts_with("crash "))
            .collect();
        assert_eq!(shown, lines);
        let text = lines.join("\n");
        for label in ["[client.dll c1c1c1c1]", "[conflict]", "[stale]"] {
            assert!(text.contains(label), "missing {label}\n{text}");
        }
        for value in ["+0xc0fa01", "+0xb1fa08", "+0xa1fa09"] {
            assert!(!text.contains(value), "{text}");
        }

        assert!(
            memory_game_search(dir, &game, "  ", None)
                .unwrap()
                .is_empty()
        );
        assert!(memory_game_search(dir, "nope", "health", None).is_err());
    }

    #[test]
    fn the_preview_follows_the_run_to_another_module() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        let game = seed_modules(dir);
        let run = "20261224T100000Z-eeee";
        let (launcher, client) = (LAUNCHER.repeat(32), CLIENT.repeat(32));
        let mut log = JsonlEventLog::create(&paths::events_path(dir, run)).unwrap();
        let mut event = |kind: EventKind, data: Value| {
            log.append(kind, data).unwrap();
        };
        let injected = |hash: &str| {
            json!({
                "step": 0, "action": "injected", "phase": "game", "game": "demo",
                "game_id": game, "target_hash": hash, "tokens": 80, "records": [],
            })
        };
        event(
            EventKind::RunStarted,
            json!({
                "goal": "find offsets", "game_id": game, "game": "demo",
                "target_hash": launcher, "workbench_mode": "external",
            }),
        );
        event(EventKind::Memory, injected(&launcher));
        let before = memory_run(dir, run).unwrap();
        assert_eq!(before.target_hash.as_deref(), Some(launcher.as_str()));

        // The run probed client.dll and showed the brief again for it.
        event(EventKind::Memory, injected(&client));
        let after = memory_run(dir, run).unwrap();
        assert_eq!(after.target_hash.as_deref(), Some(client.as_str()));
        let preview = after.brief_preview.unwrap();
        let expected = memory_game_brief(
            dir,
            &game,
            Some(&client),
            Some("find offsets"),
            Some("external"),
        )
        .unwrap();
        assert_eq!(preview, expected);
        assert!(
            preview.text.contains("target sha256:c1c1c1c1c1c1"),
            "{}",
            preview.text
        );
        // The module in use goes first among equals and hides nothing.
        let at = |text: &str, value: &str| text.find(value).unwrap_or_else(|| panic!("{text}"));
        let text = &preview.text;
        assert!(at(text, "+0xc1fa03") < at(text, "+0xa1fa06"), "{text}");
        assert!(text.contains("+0xe0fa02"), "{text}");

        // A resume without a game leaves nothing to preview.
        event(
            EventKind::RunResumed,
            json!({"game_id": null, "game": null, "target_hash": null}),
        );
        let resumed = memory_run(dir, run).unwrap();
        assert_eq!(resumed.game_id, None);
        assert!(resumed.brief_preview.is_none());
    }

    #[test]
    fn counts_and_review_cover_what_a_run_sees_of_every_current_module() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        let game = seed_modules(dir);
        // Another value for a fact that is not confirmed: a conflict, listed once.
        let client = "C:\\Games\\Demo\\client.dll";
        note_in_binary_db(dir, CLIENT, client, "Player.health", "+0xc1fa0b");

        let overview = memory_overview(dir).unwrap();
        let review = memory_review(dir).unwrap();
        let listed: Vec<(&str, &str, bool)> = review
            .facts_to_confirm
            .iter()
            .map(|f| (f.value.as_str(), &f.target_hash[..2], f.conflict))
            .collect();
        assert_eq!(
            listed,
            [
                ("+0xa1fa0a", ASSEMBLY, false),
                ("+0xa1fa06", ASSEMBLY, false),
                ("+0xc1fa03", CLIENT, true),
            ]
        );
        assert!(
            review
                .facts_to_confirm
                .iter()
                .all(|f| f.game_id.as_deref() == Some(game.as_str()))
        );

        // Two confirmed in this game, on the launcher and GameAssembly.dll, and one in the
        // other. The refuted, stale, and replaced ones are in no count.
        assert_eq!(overview.current_targets, 4);
        assert_eq!(overview.confirmed_facts, 3);
        assert_eq!(overview.target_facts, 6);
        assert_eq!(overview.stale_facts, 2);
        assert_eq!(
            overview.target_facts,
            overview.confirmed_facts + review.facts_to_confirm_total
        );
        assert_eq!(overview.review_count, review_total(&review));
        assert_eq!(review.facts_to_confirm_cutoff, None);

        // The brief of each game shows as many, and the listed ones among them.
        let games = memory_games(dir).unwrap();
        let mut in_briefs = 0;
        for summary in &games {
            let brief = memory_game_brief(dir, &summary.id, None, None, None).unwrap();
            assert_eq!(brief.facts_omitted, 0, "{}", brief.text);
            assert_eq!(brief.facts_included - brief.stale_included, summary.facts);
            in_briefs += summary.facts;
            for fact in &review.facts_to_confirm {
                let here = fact.game_id.as_deref() == Some(summary.id.as_str());
                assert_eq!(brief.text.contains(&fact.value), here, "{}", brief.text);
            }
        }
        assert_eq!(in_briefs, overview.target_facts);
    }

    #[test]
    fn counts_follow_a_patch_and_count_a_shared_build_once() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        let game = seed_modules(dir);
        let count = || {
            let o = memory_overview(dir).unwrap();
            let listed = memory_review(dir).unwrap().facts_to_confirm.len();
            [
                o.current_targets,
                o.target_facts,
                o.confirmed_facts,
                o.stale_facts,
                listed,
            ]
        };
        assert_eq!(count(), [4, 6, 3, 2, 3]);

        // The other game ships the same launcher.
        let games = memory_games(dir).unwrap();
        let other = games.iter().find(|g| g.id != game).unwrap();
        memory_assign_target(dir, &LAUNCHER.repeat(32), &other.id).unwrap();
        let games = memory_games(dir).unwrap();
        assert_eq!(games.iter().map(|g| g.facts).sum::<usize>(), 7);
        assert_eq!(count(), [4, 6, 3, 2, 3]);

        // A stale confirmed fact is no longer one of the confirmed.
        let store = SqliteStore::open(dir.join(MEMORY_DB)).unwrap();
        let launcher = store
            .re_facts(&LAUNCHER.repeat(32), None, None, 10)
            .unwrap();
        memory_fact_update(dir, "re", launcher[0].id, "stale").unwrap();
        assert_eq!(count(), [4, 5, 2, 3, 3]);

        // A patch to one module takes its facts out and leaves the other modules alone.
        store
            .re_upsert_target_linked(
                &game_target(&"c2".repeat(32), "C:\\Games\\Demo\\client.dll"),
                None,
            )
            .unwrap();
        assert_eq!(count(), [4, 4, 2, 4, 2]);
    }

    #[test]
    fn a_cut_review_list_says_how_many_facts_remain() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        {
            let store = SqliteStore::open(dir.join(MEMORY_DB)).unwrap();
            for (byte, file) in [(LAUNCHER, "demo.exe"), (CLIENT, "client.dll")] {
                let target = game_target(&byte.repeat(32), &format!("C:\\Games\\Demo\\{file}"));
                store.re_upsert_target_linked(&target, None).unwrap();
            }
            for i in 0..45 {
                let byte = if i % 2 == 0 { LAUNCHER } else { CLIENT };
                store
                    .re_note_fact(&makingrest_memory::NewFact {
                        target_hash: &byte.repeat(32),
                        kind: makingrest_memory::ReFactKind::Offset,
                        key: &format!("Field.f{i:02}"),
                        value: &format!("+0x{i:x}"),
                        status: makingrest_memory::ReStatus::Observed,
                        evidence_id: Some("ev_1"),
                        run_id: None,
                    })
                    .unwrap();
            }
        }
        let review = memory_review(dir).unwrap();
        assert_eq!(review.facts_to_confirm.len(), 40);
        assert_eq!(review.facts_to_confirm_total, 45);
        assert_eq!(
            review.facts_to_confirm_cutoff.as_deref(),
            Some("Review list limited: 40 of 45 shown, 5 remaining.")
        );
        // The cut is in the list only; the badge counts every fact.
        let overview = memory_overview(dir).unwrap();
        assert_eq!(overview.review_count, 45);
        assert_eq!((overview.target_facts, overview.confirmed_facts), (45, 0));

        // Settling listed facts brings the rest in, and the badge counts down.
        for (settled, fact) in review.facts_to_confirm[..5].iter().enumerate() {
            memory_fact_update(dir, &fact.source, fact.id, "confirm").unwrap();
            let listed = memory_review(dir).unwrap().facts_to_confirm;
            assert_eq!(listed.len(), 40);
            assert_eq!(listed[39].key, format!("field.f{}", 40 + settled));
            assert_eq!(memory_overview(dir).unwrap().review_count, 44 - settled);
        }
        let next = memory_review(dir).unwrap();
        assert_eq!(next.facts_to_confirm.len(), 40);
        assert_eq!(next.facts_to_confirm_cutoff, None);
        assert_eq!(next.facts_to_confirm.last().unwrap().key, "field.f44");
    }
}
