//! `makingrest memory stats`: the memory metrics from docs/memory-v2.md, read from the
//! state folder's event logs and the memory store. `makingrest memory tidy`: tier 1
//! curation on demand. Also the text for `memory scan`, `card`, `why`, and `import`.
//! No model is called by any of them.

use crate::{count, describe};
use makingrest_core::eventlog::{EventKind, read_events};
use makingrest_core::{paths, usage};
use makingrest_memory::{
    ImportReport, InjectionPhase, Pass, PlatformTag, ProjectIdentity, RepeatStats, Scope,
    SqliteStore, StoreHealth, SweepReport, repeat_stats,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// The numbers for one run.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RunMemoryStats {
    pub run_id: String,
    pub project: String,
    pub memory: usage::MemoryTokens,
    pub input_tokens: u64,
    pub repeats: RepeatStats,
}

/// The numbers for a set of runs and the store.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct MemoryStats {
    pub runs: Vec<RunMemoryStats>,
    pub memory: usage::MemoryTokens,
    pub input_tokens: u64,
    pub repeats: RepeatStats,
    pub health: StoreHealth,
    /// Display names for project ids in `health.by_scope`, from the projects table.
    pub project_names: BTreeMap<String, String>,
}

/// Run ids under the state folder, oldest first.
fn run_ids(state_dir: &Path) -> Vec<String> {
    let mut ids: Vec<String> = match fs::read_dir(paths::runs_dir(state_dir)) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect(),
        Err(_) => Vec::new(),
    };
    ids.sort_unstable();
    ids
}

/// Computes the stats for every run in the state folder, or for the runs of one project,
/// or for one run.
pub(crate) fn compute(
    state_dir: &Path,
    store: &SqliteStore,
    project: Option<&str>,
    run: Option<&str>,
) -> Result<MemoryStats, String> {
    let mut stats = MemoryStats::default();
    let ids = match run {
        Some(id) => vec![id.to_string()],
        None => run_ids(state_dir),
    };
    for id in ids {
        let events = read_events(&paths::events_path(state_dir, &id)).unwrap_or_default();
        let Some(started) = events.iter().find(|e| e.kind == EventKind::RunStarted) else {
            continue;
        };
        let run_project = started.data["project"].as_str().unwrap_or("").to_string();
        if project.is_some_and(|p| p != run_project) {
            continue;
        }
        // Runs from before memory v2 have no project id and used the name as scope.
        let run_scope = started.data["project_id"]
            .as_str()
            .map_or_else(|| run_project.clone(), str::to_string);
        let tokens = usage::stats_from_events(&events);
        let failures = usage::failures_from_events(&events);
        let repeats = repeat_stats(
            store,
            &Scope::Project(run_scope),
            started.at_ms as i64,
            &failures,
        )
        .map_err(|e| e.to_string())?;
        stats.memory.add(&tokens.memory);
        stats.input_tokens += tokens.totals.input;
        stats.repeats.add(repeats);
        stats.runs.push(RunMemoryStats {
            run_id: id,
            project: run_project,
            memory: tokens.memory,
            input_tokens: tokens.totals.input,
            repeats,
        });
    }
    let scope = match project {
        Some(name) => {
            let known = store.projects_named(name).map_err(|e| e.to_string())?;
            Some(Scope::Project(
                known
                    .first()
                    .map_or_else(|| name.to_string(), |p| p.id.clone()),
            ))
        }
        None => None,
    };
    stats.health = store.health(scope.as_ref()).map_err(|e| e.to_string())?;
    for row in store.projects().map_err(|e| e.to_string())? {
        stats.project_names.insert(row.id, row.name);
    }
    Ok(stats)
}

fn rate(value: Option<f64>) -> String {
    value.map_or_else(|| "none".to_string(), |v| format!("{v:.2}"))
}

fn percent(value: Option<f64>) -> String {
    value.map_or_else(|| "none".to_string(), |v| format!("{:.1}%", v * 100.0))
}

/// The report `makingrest memory stats` prints.
pub(crate) fn render(stats: &MemoryStats, scope_label: &str) -> String {
    let m = &stats.memory;
    let r = &stats.repeats;
    let h = &stats.health;
    let mut out = format!("memory stats for {scope_label}\n");
    out.push_str(&format!("runs: {}\n", stats.runs.len()));
    out.push_str(&format!(
        "memory_tokens: {} in {} injections (start {}, step {}, stuck {}, compaction {}, pull {})\n",
        m.total(),
        m.injections,
        m.start,
        m.step,
        m.stuck,
        m.compaction,
        m.pull
    ));
    out.push_str(&format!(
        "memory share of input tokens: {} of {} (each injection counted once)\n",
        percent(m.share_of(stats.input_tokens)),
        count(stats.input_tokens)
    ));
    out.push_str(&format!(
        "repeat_rate: {} ({} of {} distinct failures were known before the run)\n",
        rate(r.repeat_rate()),
        r.repeats,
        r.distinct_failures
    ));
    out.push_str(&format!(
        "warned_repeat_rate: {} ({} of {} repeats had been shown first)\n",
        rate(r.warned_repeat_rate()),
        r.warned_repeats,
        r.repeats
    ));
    let live = h.active + h.flagged;
    let confirmed = if live > 0 {
        format!("{:.1}%", h.confirmed_twice as f64 * 100.0 / live as f64)
    } else {
        "none".to_string()
    };
    out.push_str(&format!(
        "store: {} records, {} active, {} flagged, {} retired, {} superseded; {confirmed} of live records confirmed twice or more\n",
        h.total, h.active, h.flagged, h.retired, h.superseded
    ));
    for (scope, n) in &h.by_scope {
        let named = match Scope::from_db(scope) {
            Some(Scope::Project(id)) => stats.project_names.get(&id).map(|name| (name, id)),
            _ => None,
        };
        match named {
            Some((name, id)) => out.push_str(&format!("  project:{name}: {n} (id {id})\n")),
            None => out.push_str(&format!("  {scope}: {n}\n")),
        }
    }
    if !stats.runs.is_empty() {
        out.push_str("per run:\n");
        for run in &stats.runs {
            out.push_str(&format!(
                "  {}  {}  memory {} tok  repeats {}/{}  warned {}/{}\n",
                run.run_id,
                describe::shorten(&run.project, 30),
                run.memory.total(),
                run.repeats.repeats,
                run.repeats.distinct_failures,
                run.repeats.warned_repeats,
                run.repeats.repeats
            ));
        }
    }
    out
}

fn sweep_line(label: &str, report: &SweepReport) -> String {
    let mut line = format!(
        "{label}: {} normalized, {} merged, {} flagged, {} retired",
        report.normalized,
        report.merged,
        report.flagged.len(),
        report.retired.len()
    );
    if report.capped > 0 {
        line.push_str(&format!(" ({} over the cap)", report.capped));
    }
    line.push_str(&format!(
        ", {} core, {} proposed for global",
        report.core,
        report.proposals.len()
    ));
    if report.rescan {
        line.push_str(", a rescan is due");
    }
    line.push('\n');
    line
}

/// `makingrest memory tidy`: settles the candidates of runs that ended before curation,
/// then sweeps each project (or only `project`) and the global records. Facts are only
/// re checked for the project of the current folder, since that is the only one whose
/// files are at hand.
pub(crate) fn tidy(memory: &mut SqliteStore, project: Option<&str>) -> Result<String, String> {
    let mut out = String::new();
    let runs = memory.candidate_runs().map_err(|e| e.to_string())?;
    if !runs.is_empty() {
        let (mut promoted, mut merged, mut dropped) = (0, 0, 0);
        for run in &runs {
            let report = memory
                .curate_candidates(run, Pass::RunEnd { verified: false })
                .map_err(|e| e.to_string())?;
            promoted += report.promoted.len();
            merged += report.merged.len();
            dropped += report.dropped.len();
            memory.remove_candidates(run).map_err(|e| e.to_string())?;
        }
        let runs = match runs.len() {
            1 => "1 unfinished run".to_string(),
            n => format!("{n} unfinished runs"),
        };
        out.push_str(&format!(
            "candidates left by {runs}: {promoted} kept, {merged} merged, {dropped} dropped\n"
        ));
    }
    let here = std::env::current_dir()
        .ok()
        .map(|dir| ProjectIdentity::resolve(&dir));
    let mut projects = memory.projects().map_err(|e| e.to_string())?;
    if let Some(name) = project {
        let id = memory.project_for_name(name).map_err(|e| e.to_string())?;
        projects.retain(|p| p.id == id);
        if projects.is_empty() {
            return Err(format!("no project is named `{name}`"));
        }
    }
    for row in &projects {
        let root = here
            .as_ref()
            .filter(|h| h.id == row.id)
            .map(|h| h.root.clone());
        let report = memory
            .sweep(Some(&row.id), root.as_deref())
            .map_err(|e| e.to_string())?;
        out.push_str(&sweep_line(&format!("project {}", row.name), &report));
    }
    let report = memory.sweep(None, None).map_err(|e| e.to_string())?;
    out.push_str(&sweep_line("global", &report));
    Ok(out)
}

/// The id of the project with this display name. Unlike `project_for_name` this never
/// creates a project, so a typo is an error, not a new empty project.
pub(crate) fn find_project(memory: &SqliteStore, name: &str) -> Result<String, String> {
    let found = memory.projects_named(name).map_err(|e| e.to_string())?;
    match found.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => Err(format!("no project is named `{name}`")),
        _ => Err(format!(
            "more than one project is named `{name}`; use the app to pick one"
        )),
    }
}

/// `makingrest memory scan`: scans a project folder now, even when its manifests have
/// not changed.
pub(crate) fn scan(memory: &mut SqliteStore, root: &Path) -> Result<String, String> {
    let identity = ProjectIdentity::resolve(root);
    let id = memory
        .resolve_project(&identity)
        .map_err(|e| e.to_string())?;
    let data =
        makingrest_core::rescan_project(memory, &id, &identity.root).map_err(|e| e.to_string())?;
    let n = |key: &str| data[key].as_u64().unwrap_or(0);
    Ok(format!(
        "scanned project {}: {} facts found, {} written, {} already known\n",
        identity.name,
        n("facts"),
        n("written"),
        n("confirmed")
    ))
}

/// `makingrest memory card`: the project card as a run sees it.
pub(crate) fn card(memory: &SqliteStore, project_id: &str) -> Result<String, String> {
    let card = memory
        .project_card(
            &Scope::Project(project_id.to_string()),
            PlatformTag::current(),
        )
        .map_err(|e| e.to_string())?;
    if card.text.is_empty() {
        return Ok("the project card is empty\n".to_string());
    }
    Ok(format!(
        "{}\n\n{} tokens, {} notes\n",
        card.text,
        card.tokens,
        card.rows.len()
    ))
}

/// `makingrest memory why <run>`: what memory a run was shown, by phase and step, how it
/// turned out, and what the run wrote to memory.
pub(crate) fn why(memory: &SqliteStore, run_id: &str) -> Result<String, String> {
    let injections = memory
        .injections_for_run(run_id)
        .map_err(|e| e.to_string())?;
    let written = memory.records_for_run(run_id).map_err(|e| e.to_string())?;
    let mut out = format!("run {run_id}\n");
    if injections.is_empty() {
        out.push_str("no memory was shown to this run\n");
    }
    for phase in InjectionPhase::ALL {
        let shown: Vec<_> = injections.iter().filter(|i| i.phase == phase).collect();
        if shown.is_empty() {
            continue;
        }
        let tokens: usize = shown.iter().map(|i| i.tokens).sum();
        out.push_str(&format!(
            "{phase}: {} records, {tokens} tokens\n",
            shown.len()
        ));
        for i in shown {
            let note = memory
                .get(i.record)
                .map(|r| describe::shorten(&r.body.note, 100))
                .unwrap_or_else(|_| "(purged)".to_string());
            let outcome = match (i.followed, i.outcome.as_deref()) {
                (_, Some(outcome)) => outcome.to_string(),
                (Some(true), None) => "followed".to_string(),
                (Some(false), None) => "not followed".to_string(),
                (None, None) => "no outcome yet".to_string(),
            };
            out.push_str(&format!(
                "  step {} m{} {} tokens, {outcome}: {note}\n",
                i.step, i.record.0, i.tokens
            ));
        }
    }
    if written.is_empty() {
        out.push_str("nothing was written to memory\n");
    } else {
        out.push_str("written to memory:\n");
        for r in &written {
            out.push_str(&format!(
                "  m{} {} {}: {}\n",
                r.id.0,
                r.body.kind,
                r.status,
                describe::shorten(&r.body.note, 100)
            ));
        }
    }
    Ok(out)
}

/// What `makingrest memory import` prints.
pub(crate) fn import_summary(report: &ImportReport) -> String {
    let mut out = format!(
        "imported {} notes, skipped {} already in memory and {} deleted earlier\n",
        report.added.len(),
        report.duplicates,
        report.tombstoned
    );
    for refused in &report.refused {
        out.push_str(&format!("refused {refused}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_state_folder_still_prints_numbers() {
        let state = tempfile::tempdir().unwrap();
        let store = SqliteStore::in_memory().unwrap();
        let stats = compute(state.path(), &store, None, None).unwrap();
        assert!(stats.runs.is_empty());
        let text = render(&stats, "all projects");
        assert!(text.contains("runs: 0"), "{text}");
        assert!(text.contains("memory_tokens: 0 in 0 injections"), "{text}");
        assert!(text.contains("repeat_rate: none"), "{text}");
        assert!(text.contains("store: 0 records"), "{text}");
    }
}
