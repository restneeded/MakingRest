//! The commands the window can call, and the app's shared state.

use crate::backend::{self, Launched, ResumeRequest, RunSummary, StartRequest};
use crate::catalog::{self, ProviderModels};
use crate::claude_setup::{ClaudeSetup, ClaudeSetupState, SetupStep};
use crate::defaults::{self, Defaults};
use crate::diagnostics::{self, DiagnosticsOut};
use crate::keys::{self, TestResult};
use crate::memory_view;
use crate::menu_ai::{self, MenuAiRequest, MenuAiResult};
use crate::menu_check::{self, MenuCheck};
use crate::readiness::{self as ready, ReadinessReport};
use crate::run_interview::{self as interview, RunInterviewRequest, RunInterviewResult};
use crate::updater::{self, UpdateStatus, Updater};
use makingrest_core::paths;
use makingrest_core::{draft, inbox};
use makingrest_remote::PairingAttempt;
use makingrest_remote::client::{AgentState, UnpairedAgent};
use makingrest_wbcore::menu::{self, MenuTemplate, MenuTemplateList};
use makingrest_wbcore::runtime_driver::{
    self, BrokenRuntimeDriver, RuntimeDriver, UserRuntimeDriver,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::State;

#[derive(Serialize)]
struct RuntimeDriverList {
    drivers: Vec<RuntimeDriver>,
    broken: Vec<BrokenRuntimeDriver>,
}

pub struct AppState {
    state_dir: PathBuf,
    /// Runs this window started, by run id.
    launched: Mutex<HashMap<String, Launched>>,
    /// The model catalog from the last listing, kept until Refresh or a key change.
    catalog: Mutex<Option<Vec<ProviderModels>>>,
    updater: Arc<Updater>,
    claude: Arc<ClaudeSetupState>,
}

impl AppState {
    fn cli(&self) -> Result<PathBuf, String> {
        backend::find_cli().ok_or_else(|| {
            "Could not find the makingrest CLI. Reinstall MakingRest, or set MAKINGREST_CLI to its path.".to_string()
        })
    }

    /// Whether a process is running this run: one the app started, or one from the
    /// command line that is keeping its live marker fresh.
    fn live(&self, id: &str) -> bool {
        let started_here = {
            let mut launched = self.launched.lock().unwrap_or_else(|e| e.into_inner());
            match launched.get_mut(id) {
                Some(l) => matches!(l.child.try_wait(), Ok(None)),
                None => false,
            }
        };
        started_here || inbox::is_live(&paths::run_dir(&self.state_dir, id))
    }

    fn forget_catalog(&self) {
        *self.catalog.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn output_path(&self, id: &str) -> Option<PathBuf> {
        let launched = self.launched.lock().unwrap_or_else(|e| e.into_inner());
        launched.get(id).map(|l| l.output.clone())
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
}

/// Only the latest part of a launched CLI's output is useful beside the event stream.
fn output_tail(path: &Path) -> Option<String> {
    const MAX_OUTPUT: u64 = 256 * 1024;
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(MAX_OUTPUT)))
        .ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_OUTPUT).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[derive(Serialize)]
struct Overview {
    version: &'static str,
    state_dir: String,
    cli: Option<String>,
    /// The user's Desktop folder, where a run works when no folder is chosen.
    desktop_dir: String,
    platform: &'static str,
}

#[tauri::command]
async fn overview(state: State<'_, AppState>) -> Result<Overview, String> {
    Ok(Overview {
        version: env!("CARGO_PKG_VERSION"),
        state_dir: state.state_dir.display().to_string(),
        cli: backend::find_cli().map(|p| p.display().to_string()),
        desktop_dir: desktop_folder().display().to_string(),
        platform: std::env::consts::OS,
    })
}

#[tauri::command]
async fn list_runs(state: State<'_, AppState>) -> Result<Vec<RunSummary>, String> {
    let dir = state.state_dir.clone();
    let ids = backend::run_ids(&dir);
    let live: std::collections::HashSet<String> =
        ids.iter().filter(|id| state.live(id)).cloned().collect();
    blocking(move || {
        let tasks = backend::open_tasks(&dir);
        Ok(ids
            .iter()
            .map(|id| backend::summarize(&dir, id, tasks.as_ref(), live.contains(id)))
            .collect())
    })
    .await
}

/// Active summaries for frequent sidebar refreshes, without touching historical logs.
#[tauri::command]
async fn active_runs(state: State<'_, AppState>) -> Result<Vec<RunSummary>, String> {
    let dir = state.state_dir.clone();
    let ids: Vec<String> = backend::run_ids(&dir)
        .into_iter()
        .filter(|id| state.live(id))
        .collect();
    blocking(move || {
        let tasks = backend::open_tasks(&dir);
        Ok(ids
            .iter()
            .map(|id| backend::summarize(&dir, id, tasks.as_ref(), true))
            .collect())
    })
    .await
}

#[derive(Serialize)]
struct RunDetail {
    summary: RunSummary,
    events: Vec<backend::EventOut>,
    tasks: Vec<backend::TaskOut>,
    screens: Vec<String>,
    memory: Vec<backend::MemoryOut>,
    output: Option<String>,
    run_dir: String,
    /// Messages the person sent that the run has not read yet.
    queued: Vec<inbox::Queued>,
    /// The reply the model is writing now, while it streams.
    draft: Option<draft::DraftView>,
    /// Pass to `watch_run` to wait for the next change.
    stamp: String,
    /// More events follow the ones sent: read again from after the last one.
    more: bool,
    /// When only the newest part of the run was sent (`tail`), the events before it that
    /// were left out, which is also the first one sent.
    skipped: u64,
    /// With `skipped`, the earlier events the newest part needs to make sense: the plan,
    /// and the start and plan of each executor still working.
    context: Vec<backend::EventOut>,
}

#[tauri::command]
async fn run_detail(
    state: State<'_, AppState>,
    id: String,
    from_seq: u64,
    tail: Option<u32>,
) -> Result<RunDetail, String> {
    if !backend::valid_run_id(&id) {
        return Err(format!("`{id}` is not a run id"));
    }
    let dir = state.state_dir.clone();
    let live = state.live(&id);
    let output = state.output_path(&id);
    blocking(move || {
        // Taken first, so a change made while the rest is read still wakes the next wait.
        let stamp = backend::run_stamp(&dir, &id);
        let tasks = backend::open_tasks(&dir);
        // Opening a run reads only its newest part when asked, from the end of the log,
        // rather than all of it a page at a time.
        let (events, more, skipped, context) = match tail {
            Some(max) if from_seq == 0 => {
                let events = backend::events_tail(&dir, &id, max.max(1) as usize);
                let skipped = events.first().map_or(0, |e| e.seq);
                let context = if skipped > 0 {
                    backend::run_context(&dir, &id, skipped)
                } else {
                    Vec::new()
                };
                (events, false, skipped, context)
            }
            _ => {
                let (events, more) = backend::events_page(&dir, &id, from_seq);
                (events, more, 0, Vec::new())
            }
        };
        Ok(RunDetail {
            stamp,
            more,
            skipped,
            context,
            draft: backend::draft_of(&dir, &id),
            summary: backend::summarize(&dir, &id, tasks.as_ref(), live),
            events,
            tasks: backend::tasks_of(tasks.as_ref(), &id),
            screens: backend::screens_of(&dir, &id),
            memory: backend::memory_for_run(&dir, &id),
            output: output.as_deref().and_then(output_tail),
            run_dir: paths::run_dir(&dir, &id).display().to_string(),
            queued: inbox::pending(&paths::run_dir(&dir, &id)),
        })
    })
    .await
}

#[derive(Serialize)]
struct DraftOut {
    draft: Option<draft::DraftView>,
    stamp: String,
}

/// Only the reply being written, for when nothing else about the run changed.
#[tauri::command]
async fn run_draft(state: State<'_, AppState>, id: String) -> Result<DraftOut, String> {
    if !backend::valid_run_id(&id) {
        return Err(format!("`{id}` is not a run id"));
    }
    let dir = &state.state_dir;
    let stamp = backend::run_stamp(dir, &id);
    Ok(DraftOut {
        draft: backend::draft_of(dir, &id),
        stamp,
    })
}

/// Returns once the run has something new to show, or after a while with nothing, so the
/// window hears about a step within a tenth of a second without reading the run each time.
#[tauri::command]
async fn watch_run(
    state: State<'_, AppState>,
    id: String,
    stamp: String,
) -> Result<String, String> {
    if !backend::valid_run_id(&id) {
        return Err(format!("`{id}` is not a run id"));
    }
    let dir = state.state_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        backend::wait_for_change(&dir, &id, &stamp, Duration::from_secs(15))
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn screenshot(
    state: State<'_, AppState>,
    id: String,
    name: String,
    max_width: Option<u32>,
) -> Result<String, String> {
    let dir = state.state_dir.clone();
    blocking(move || backend::screenshot(&dir, &id, &name, max_width)).await
}

/// One event's data with the whole of a tool result, for a call the person opened.
#[tauri::command]
async fn event_data(
    state: State<'_, AppState>,
    id: String,
    seq: u64,
) -> Result<Option<serde_json::Value>, String> {
    if !backend::valid_run_id(&id) {
        return Err(format!("`{id}` is not a run id"));
    }
    Ok(backend::event_data(&state.state_dir, &id, seq))
}

#[tauri::command]
async fn start_run(state: State<'_, AppState>, request: StartRequest) -> Result<String, String> {
    let args = backend::run_args(&request)?;
    backend::checked_game_dir(&request.game_dir)?;
    let cli = state.cli()?;
    // No folder chosen means the user's Desktop.
    let workdir = match request.workdir.trim() {
        "" => desktop_folder(),
        dir => PathBuf::from(dir),
    };
    fs::create_dir_all(&workdir)
        .map_err(|e| format!("could not create {}: {e}", workdir.display()))?;
    // Waiting for the run id can take seconds, so it runs off the async workers.
    let dir = state.state_dir.clone();
    let launched = tauri::async_runtime::spawn_blocking(move || {
        backend::launch(&cli, &args, Some(&workdir), &dir)
    })
    .await
    .map_err(|e| e.to_string())??;
    let id = launched.run_id.clone();
    state
        .launched
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.clone(), launched);
    Ok(id)
}

#[tauri::command]
async fn resume_run(state: State<'_, AppState>, request: ResumeRequest) -> Result<String, String> {
    let cli = state.cli()?;
    let dir = state.state_dir.clone();
    let launched =
        tauri::async_runtime::spawn_blocking(move || backend::resume(&cli, &request, &dir))
            .await
            .map_err(|e| e.to_string())??;
    let id = launched.run_id.clone();
    state
        .launched
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.clone(), launched);
    Ok(id)
}

#[derive(Serialize)]
struct SendResult {
    /// The run was going and will read the message at its next step.
    queued: bool,
    /// The run had ended or stopped, so it was continued with the message.
    continued: bool,
}

/// Sends a message to a run. A run that is going reads it at its next step. A run that
/// has ended or stopped is continued with it, as a follow up. With `executor`, the message
/// goes to that executor of the planner's run instead, which reads it at its next step.
/// `max_steps` and `max_time` are the new limits of a run that is continued; one that has
/// used up its limits is not continued without them. `game_dir` and `workdir` change its
/// folders, as in a resume.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn send_message(
    state: State<'_, AppState>,
    id: String,
    text: String,
    executor: Option<u32>,
    max_steps: Option<u32>,
    max_time: Option<String>,
    game_dir: Option<String>,
    workdir: Option<String>,
) -> Result<SendResult, String> {
    if !backend::valid_run_id(&id) {
        return Err(format!("`{id}` is not a run id"));
    }
    let run_dir = paths::run_dir(&state.state_dir, &id);
    if !paths::events_path(&state.state_dir, &id).is_file() {
        return Err(format!("There is no run `{id}`."));
    }
    if let Some(number) = executor {
        inbox::push(
            &backend::executor_inbox(&state.state_dir, &id, number),
            &text,
        )?;
        return Ok(SendResult {
            queued: true,
            continued: false,
        });
    }
    let request = ResumeRequest {
        run: id.clone(),
        max_steps,
        max_time,
        game_dir,
        workdir,
        ..ResumeRequest::default()
    };
    if !state.live(&id) {
        // Asked first, like the limits, so no message waits for a run that did not go on.
        backend::checked_game_dir(request.game_dir.as_deref().unwrap_or_default())?;
        backend::checked_workdir(&request)?;
        let dir = state.state_dir.clone();
        let request = request.clone();
        blocking(move || {
            let tasks = backend::open_tasks(&dir);
            let summary = backend::summarize(&dir, &request.run, tasks.as_ref(), false);
            backend::spent_budget_refusal(&summary, &request).map_or(Ok(()), Err)
        })
        .await?;
    }
    inbox::push(&run_dir, &text)?;
    let live = {
        let dir = state.state_dir.clone();
        let started_here = {
            let mut launched = state.launched.lock().unwrap_or_else(|e| e.into_inner());
            launched
                .get_mut(&id)
                .is_some_and(|l| matches!(l.child.try_wait(), Ok(None)))
        };
        let id = id.clone();
        started_here
            || tauri::async_runtime::spawn_blocking(move || {
                inbox::is_live(&paths::run_dir(&dir, &id))
            })
            .await
            .map_err(|e| e.to_string())?
    };
    if live {
        return Ok(SendResult {
            queued: true,
            continued: false,
        });
    }
    let cli = state.cli()?;
    let dir = state.state_dir.clone();
    let launched =
        tauri::async_runtime::spawn_blocking(move || backend::resume(&cli, &request, &dir))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| {
                format!("Your message is saved, but the run could not be continued: {e}")
            })?;
    state
        .launched
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, launched);
    Ok(SendResult {
        queued: false,
        continued: true,
    })
}

/// Asks a run to stop with `makingrest stop`, the same switch the CLI and the hotkey use.
/// With `executor`, only that executor of the run stops, and its planner goes on.
#[tauri::command]
async fn stop_run(
    state: State<'_, AppState>,
    id: String,
    executor: Option<u32>,
) -> Result<String, String> {
    if !backend::valid_run_id(&id) {
        return Err(format!("`{id}` is not a run id"));
    }
    let cli = state.cli()?;
    let mut args = vec!["stop".to_string(), "--run".into(), id];
    if let Some(number) = executor {
        args.extend(["--executor".into(), number.to_string()]);
    }
    let dir = state.state_dir.clone();
    tauri::async_runtime::spawn_blocking(move || backend::run_cli(&cli, &args, &dir))
        .await
        .map_err(|e| e.to_string())?
        .map(|out| out.trim().to_string())
}

/// Changes the model a planner's run hands its work to, with `makingrest set-executor`:
/// a running run takes it at its next handoff, a stopped one when it is resumed.
#[tauri::command]
async fn set_executor(
    state: State<'_, AppState>,
    id: String,
    model: String,
) -> Result<String, String> {
    if !backend::valid_run_id(&id) {
        return Err(format!("`{id}` is not a run id"));
    }
    let model = model.trim().to_string();
    if !model.contains(':') {
        return Err(
            "The executor needs the form provider:model, such as openrouter:minimax/minimax-m4."
                .into(),
        );
    }
    let cli = state.cli()?;
    let args = vec![
        "set-executor".to_string(),
        "--run".into(),
        id,
        "--model".into(),
        model,
    ];
    let dir = state.state_dir.clone();
    tauri::async_runtime::spawn_blocking(move || backend::run_cli(&cli, &args, &dir))
        .await
        .map_err(|e| e.to_string())?
        .map(|out| out.trim().to_string())
}

/// Changes the model of a run's own conversation, with `makingrest set-planner`: a
/// running run takes it at its next step, a stopped one when it is resumed.
#[tauri::command]
async fn set_planner(
    state: State<'_, AppState>,
    id: String,
    model: String,
) -> Result<String, String> {
    if !backend::valid_run_id(&id) {
        return Err(format!("`{id}` is not a run id"));
    }
    let model = model.trim().to_string();
    if !model.contains(':') {
        return Err(
            "The model needs the form provider:model, such as openrouter:minimax/minimax-m4."
                .into(),
        );
    }
    let cli = state.cli()?;
    let args = vec![
        "set-planner".to_string(),
        "--run".into(),
        id,
        "--model".into(),
        model,
    ];
    let dir = state.state_dir.clone();
    tauri::async_runtime::spawn_blocking(move || backend::run_cli(&cli, &args, &dir))
        .await
        .map_err(|e| e.to_string())?
        .map(|out| out.trim().to_string())
}

/// Names a run, running or not. An empty name lets it go by its goal again. Returns the
/// name as it was kept.
#[tauri::command]
async fn rename_run(
    state: State<'_, AppState>,
    id: String,
    title: String,
) -> Result<Option<String>, String> {
    let dir = state.state_dir.clone();
    blocking(move || backend::rename_run(&dir, &id, &title)).await
}

/// Asks a running run to compact its conversation at the start of its next step.
#[tauri::command]
async fn compact_run(state: State<'_, AppState>, id: String) -> Result<(), String> {
    if !backend::valid_run_id(&id) {
        return Err(format!("`{id}` is not a run id"));
    }
    if !paths::events_path(&state.state_dir, &id).is_file() {
        return Err(format!("There is no run `{id}`."));
    }
    inbox::request_compact(&paths::run_dir(&state.state_dir, &id))
}

#[tauri::command]
async fn list_windows(state: State<'_, AppState>) -> Result<Value, String> {
    let cli = state.cli()?;
    let dir = state.state_dir.clone();
    blocking(move || {
        let out = backend::run_cli(&cli, &["windows".into(), "--json".into()], &dir)?;
        serde_json::from_str(&out).map_err(|e| format!("could not read the window list: {e}"))
    })
    .await
}

#[tauri::command]
async fn memory_history(
    state: State<'_, AppState>,
    id: u64,
) -> Result<Vec<backend::HistoryOut>, String> {
    let dir = state.state_dir.clone();
    blocking(move || backend::memory_history(&dir, id)).await
}

#[tauri::command]
async fn memory_projects(
    state: State<'_, AppState>,
) -> Result<Vec<memory_view::ProjectOut>, String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_projects(&dir)).await
}

#[tauri::command]
async fn memory_games(
    state: State<'_, AppState>,
) -> Result<Vec<makingrest_memory::GameSummary>, String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_games(&dir)).await
}

#[tauri::command]
async fn memory_game(
    state: State<'_, AppState>,
    id: String,
) -> Result<memory_view::GameDetailOut, String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_game(&dir, &id)).await
}

#[tauri::command]
async fn memory_game_update(
    state: State<'_, AppState>,
    id: String,
    patch: makingrest_memory::GamePatch,
) -> Result<memory_view::GameDetailOut, String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_game_update(&dir, &id, &patch)).await
}

#[tauri::command]
async fn memory_game_merge(
    state: State<'_, AppState>,
    keep: String,
    other: String,
) -> Result<memory_view::GameDetailOut, String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_game_merge(&dir, &keep, &other)).await
}

#[tauri::command]
async fn memory_fact_update(
    state: State<'_, AppState>,
    source: String,
    id: i64,
    op: String,
) -> Result<String, String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_fact_update(&dir, &source, id, &op)).await
}

#[tauri::command]
async fn memory_game_brief(
    state: State<'_, AppState>,
    id: String,
    target_hash: Option<String>,
    goal: Option<String>,
    mode: Option<String>,
) -> Result<makingrest_memory::GameBrief, String> {
    let dir = state.state_dir.clone();
    blocking(move || {
        memory_view::memory_game_brief(
            &dir,
            &id,
            target_hash.as_deref(),
            goal.as_deref(),
            mode.as_deref(),
        )
    })
    .await
}

#[tauri::command]
async fn memory_game_search(
    state: State<'_, AppState>,
    id: String,
    query: String,
    target_hash: Option<String>,
) -> Result<Vec<String>, String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_game_search(&dir, &id, &query, target_hash.as_deref()))
        .await
}

#[tauri::command]
async fn memory_playbook(
    state: State<'_, AppState>,
    filters: memory_view::PlaybookFilters,
) -> Result<Vec<backend::MemoryOut>, String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_playbook(&dir, &filters)).await
}

/// Deletes all memory. Refused while a run is going, since the run has the database open.
#[tauri::command]
async fn memory_wipe(state: State<'_, AppState>) -> Result<String, String> {
    let going: Vec<String> = fs::read_dir(paths::runs_dir(&state.state_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|id| state.live(id))
        .collect();
    if let Some(id) = going.first() {
        return Err(format!(
            "Run {id} is going and uses memory. Stop it, then clean memory."
        ));
    }
    let dir = state.state_dir.clone();
    blocking(move || backend::memory_wipe(&dir)).await
}

/// Pin, unpin, retire, restore, delete, or purge a record.
#[tauri::command]
async fn memory_update(state: State<'_, AppState>, id: u64, op: String) -> Result<String, String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_update(&dir, id, &op)).await
}

#[tauri::command]
async fn memory_set_scope(
    state: State<'_, AppState>,
    id: u64,
    scope: String,
) -> Result<(), String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_set_scope(&dir, id, &scope)).await
}

#[tauri::command]
async fn memory_edit(
    state: State<'_, AppState>,
    id: u64,
    trigger: String,
    action: String,
) -> Result<(), String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_edit(&dir, id, &trigger, &action)).await
}

#[tauri::command]
async fn memory_merge(state: State<'_, AppState>, keep: u64, other: u64) -> Result<(), String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_merge(&dir, keep, other)).await
}

#[tauri::command]
async fn memory_card(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<memory_view::CardOut, String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_card(&dir, &project_id)).await
}

#[tauri::command]
async fn memory_save_layout(
    state: State<'_, AppState>,
    project_id: String,
    sections: Vec<memory_view::SectionOut>,
) -> Result<memory_view::CardOut, String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_save_layout(&dir, &project_id, &sections)).await
}

#[tauri::command]
async fn memory_rescan(state: State<'_, AppState>, project_id: String) -> Result<String, String> {
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_rescan(&dir, &project_id)).await
}

#[tauri::command]
async fn memory_run(
    state: State<'_, AppState>,
    id: String,
) -> Result<memory_view::RunMemoryOut, String> {
    if !backend::valid_run_id(&id) {
        return Err(format!("`{id}` is not a run id"));
    }
    let dir = state.state_dir.clone();
    blocking(move || memory_view::memory_run(&dir, &id)).await
}

/// Adds a note with `makingrest memory --add`, so it gets the same starting confidence as
/// a note added from the CLI.
#[tauri::command]
async fn memory_add(
    state: State<'_, AppState>,
    text: String,
    kind: String,
    project: Option<String>,
) -> Result<String, String> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err("Write the note first.".into());
    }
    let cli = state.cli()?;
    let mut args = vec![
        "memory".to_string(),
        "--add".into(),
        text,
        "--kind".into(),
        kind,
    ];
    if let Some(project) = project
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
    {
        args.push("--project".into());
        args.push(project);
    }
    let dir = state.state_dir.clone();
    blocking(move || backend::run_cli(&cli, &args, &dir).map(|out| out.trim().to_string())).await
}

/// Every workbench tool and service, probed for Settings' "Ready to use" card.
#[tauri::command]
async fn readiness(state: State<'_, AppState>) -> Result<ReadinessReport, String> {
    let dir = state.state_dir.clone();
    tauri::async_runtime::spawn_blocking(move || ready::report(&dir))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn menu_templates(state: State<'_, AppState>) -> Result<MenuTemplateList, String> {
    menu::list_templates(&state.state_dir).map_err(|e| e.to_string())
}

#[tauri::command]
async fn menu_template_save(
    state: State<'_, AppState>,
    template: MenuTemplate,
) -> Result<MenuTemplate, String> {
    menu::save_template(&state.state_dir, &template).map_err(|e| e.to_string())
}

/// Checks a saved template as a build would, with `makingrest-wb menu check`.
#[tauri::command]
async fn menu_template_check(state: State<'_, AppState>, id: String) -> Result<MenuCheck, String> {
    let dir = state.state_dir.clone();
    tauri::async_runtime::spawn_blocking(move || menu_check::check(&dir, &id))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn menu_template_delete(state: State<'_, AppState>, id: String) -> Result<(), String> {
    menu::delete_template(&state.state_dir, &id).map_err(|e| e.to_string())
}

#[tauri::command]
async fn menu_template_duplicate(
    state: State<'_, AppState>,
    id: String,
    name: Option<String>,
) -> Result<MenuTemplate, String> {
    menu::duplicate_template(&state.state_dir, &id, name.as_deref()).map_err(|e| e.to_string())
}

#[tauri::command]
async fn runtime_drivers(state: State<'_, AppState>) -> Result<RuntimeDriverList, String> {
    let mut drivers = runtime_driver::builtin().map_err(|e| e.to_string())?;
    let personal = runtime_driver::list_user(&state.state_dir).map_err(|e| e.to_string())?;
    drivers.extend(personal.drivers);
    Ok(RuntimeDriverList {
        drivers,
        broken: personal.broken,
    })
}

#[tauri::command]
async fn runtime_driver_save(
    state: State<'_, AppState>,
    driver: UserRuntimeDriver,
    replace: Option<bool>,
) -> Result<RuntimeDriver, String> {
    runtime_driver::save_user(&state.state_dir, &driver, replace.unwrap_or(false))
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn runtime_driver_delete(state: State<'_, AppState>, id: String) -> Result<(), String> {
    runtime_driver::remove_user(&state.state_dir, &id).map_err(|e| e.to_string())
}

/// Asks the configured default model to describe or edit an overlay menu template.
#[tauri::command]
async fn menu_ai_chat(
    state: State<'_, AppState>,
    request: MenuAiRequest,
) -> Result<MenuAiResult, String> {
    let dir = state.state_dir.clone();
    tauri::async_runtime::spawn_blocking(move || menu_ai::chat(&dir, &request))
        .await
        .map_err(|e| e.to_string())?
}

/// Checks a run before it starts: what is missing comes back as questions, and otherwise the
/// request to start. It starts nothing; that is `start_run`.
#[tauri::command]
async fn run_interview(
    state: State<'_, AppState>,
    request: RunInterviewRequest,
) -> Result<RunInterviewResult, String> {
    let dir = state.state_dir.clone();
    blocking(move || interview::run(&dir, &request)).await
}

#[tauri::command]
async fn settings(state: State<'_, AppState>) -> Result<backend::Settings, String> {
    let dir = state.state_dir.clone();
    blocking(move || Ok(backend::settings(&dir))).await
}

#[tauri::command]
async fn save_settings(
    state: State<'_, AppState>,
    raw: String,
) -> Result<backend::Settings, String> {
    let dir = state.state_dir.clone();
    blocking(move || backend::save_settings(&dir, &raw)).await
}

#[tauri::command]
async fn get_defaults(state: State<'_, AppState>) -> Result<Defaults, String> {
    let dir = state.state_dir.clone();
    blocking(move || defaults::read(&dir)).await
}

#[tauri::command]
async fn save_defaults(state: State<'_, AppState>, defaults: Defaults) -> Result<Defaults, String> {
    let dir = state.state_dir.clone();
    blocking(move || defaults::save(&dir, &defaults)).await
}

/// Saves a key in the system key store. The key comes in once and is never sent back.
#[tauri::command]
async fn save_key(
    state: State<'_, AppState>,
    provider: String,
    key: String,
) -> Result<backend::Settings, String> {
    let dir = state.state_dir.clone();
    let settings = blocking(move || {
        keys::save_key(&dir, &provider, &key)?;
        Ok(backend::settings(&dir))
    })
    .await?;
    state.forget_catalog();
    Ok(settings)
}

#[tauri::command]
async fn remove_key(
    state: State<'_, AppState>,
    provider: String,
) -> Result<backend::Settings, String> {
    let dir = state.state_dir.clone();
    let settings = blocking(move || {
        keys::remove_key(&provider)?;
        Ok(backend::settings(&dir))
    })
    .await?;
    state.forget_catalog();
    Ok(settings)
}

#[tauri::command]
async fn test_key(state: State<'_, AppState>, provider: String) -> Result<TestResult, String> {
    let dir = state.state_dir.clone();
    tauri::async_runtime::spawn_blocking(move || keys::test_key(&dir, &provider))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn model_suggestions(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let dir = state.state_dir.clone();
    blocking(move || {
        let tasks = backend::open_tasks(&dir);
        let recent: Vec<RunSummary> = backend::run_ids(&dir)
            .iter()
            .take(30)
            .map(|id| backend::summarize(&dir, id, tasks.as_ref(), false))
            .collect();
        Ok(backend::model_suggestions(&dir, &recent))
    })
    .await
}

/// Opens a folder, such as a run folder or the state folder, in the file manager.
/// Every model each ready provider offers. The answer is kept for the session, and
/// `refresh` asks the providers again.
#[tauri::command]
async fn list_models(
    state: State<'_, AppState>,
    refresh: bool,
) -> Result<Vec<ProviderModels>, String> {
    if !refresh
        && let Some(kept) = state
            .catalog
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    {
        return Ok(kept);
    }
    let dir = state.state_dir.clone();
    let fresh = tauri::async_runtime::spawn_blocking(move || catalog::list_all(&dir))
        .await
        .map_err(|e| e.to_string())??;
    *state.catalog.lock().unwrap_or_else(|e| e.into_inner()) = Some(fresh.clone());
    Ok(fresh)
}

/// A small preview of an image file, as a data URL, for the visual goal thumbnails.
#[tauri::command]
async fn image_preview(path: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || backend::image_preview(Path::new(&path)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn open_folder(path: String) -> Result<(), String> {
    let path = PathBuf::from(path);
    if !path.is_dir() {
        return Err(format!("{} is not a folder", path.display()));
    }
    let opener = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener)
        .arg(&path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not open {}: {e}", path.display()))
}

/// The monitors, for the monitor pickers.
#[tauri::command]
async fn list_monitors() -> Result<Vec<makingrest_control::Monitor>, String> {
    blocking(|| {
        let mut desktop = makingrest_control::native_desktop().map_err(|e| e.to_string())?;
        desktop.monitors().map_err(|e| e.to_string())
    })
    .await
}

/// Pending agent pairing attempts, keyed by endpoint, while the code is displayed.
static AGENT_PAIRING: std::sync::OnceLock<Mutex<HashMap<String, Arc<PairingAttempt>>>> =
    std::sync::OnceLock::new();

fn agent_pairing() -> std::sync::MutexGuard<'static, HashMap<String, Arc<PairingAttempt>>> {
    AGENT_PAIRING
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn wbcore_home(state: &AppState) {
    if std::env::var_os("MAKINGREST_HOME").is_none() {
        unsafe {
            std::env::set_var("MAKINGREST_HOME", &state.state_dir);
        }
    }
}

/// Agent pairing and reachability for the DMA panel.
#[tauri::command]
async fn agent_status(
    state: State<'_, AppState>,
    endpoint: Option<String>,
) -> Result<Value, String> {
    wbcore_home(&state);
    blocking(move || {
        let state = makingrest_remote::client::agent_state(endpoint.as_deref())
            .map_err(|e| e.to_string())?;
        Ok(agent_status_json(state, |agent| {
            let attempts = agent_pairing();
            let attempt = attempts.get(&agent.endpoint)?;
            attempt.live_code(agent).map(str::to_string)
        }))
    })
    .await
}

/// The DMA panel's view of `state`. `live_code` gives the code of a pairing this app has
/// started with an agent that still waits, so the panel can show it again.
fn agent_status_json(
    state: AgentState,
    live_code: impl Fn(&UnpairedAgent) -> Option<String>,
) -> Value {
    match state {
        AgentState::NotPaired(None) => serde_json::json!({
            "paired": false,
            "reachable": false,
            "status": "not_installed",
            "failure": {
                "code": "AgentUnpaired",
                "message": "no paired agent is stored on this harness",
                "fix": "copy the agent to the game PC, run it, then pair with its host:port",
            },
        }),
        AgentState::NotPaired(Some(e)) => serde_json::json!({
            "paired": false,
            "reachable": false,
            "status": "unreachable",
            "fix": e.fix,
            "failure": e,
        }),
        AgentState::AwaitingPairing(agent) => serde_json::json!({
            "paired": false,
            "reachable": true,
            "status": "awaiting_pairing",
            "pair_code": live_code(&agent),
            "identity_changed": agent.identity_changed,
            "endpoint": agent.endpoint,
            "agent_version": agent.agent_version,
        }),
        AgentState::Paired(p, hello) => {
            let stale = hello.version != env!("CARGO_PKG_VERSION");
            serde_json::json!({
                "paired": true,
                "reachable": true,
                "status": if stale { "stale" } else { "paired" },
                "endpoint": p.endpoint,
                "device_id": p.device_id,
                "agent_version": hello.version,
                "protocol": hello.protocol,
                "stale": stale,
            })
        }
        AgentState::Unreachable(p, e) => serde_json::json!({
            "paired": true,
            "reachable": false,
            "status": match e.code.as_str() {
                "AgentStale" => "stale",
                "AgentTlsPinMismatch" => "pin_mismatch",
                _ => "unreachable",
            },
            "endpoint": p.endpoint,
            "device_id": p.device_id,
            "fix": e.fix,
            "failure": e,
        }),
    }
}

/// Copies `payload\bin\makingrest-agent.exe` to a folder/drive for the game PC.
#[tauri::command]
async fn agent_copy(state: State<'_, AppState>, dest: String) -> Result<Value, String> {
    wbcore_home(&state);
    blocking(move || {
        let payload = makingrest_payload::Payload::discover().map_err(|e| e.to_string())?;
        let resolved = payload
            .resolve("makingrest-agent")
            .map_err(|e| e.to_string())?;
        let target = if dest.trim().is_empty() {
            desktop_folder()
        } else {
            PathBuf::from(dest.trim())
        };
        let to = if target.is_dir() || target.to_string_lossy().ends_with('\\') {
            target.join(makingrest_remote::AGENT_EXE)
        } else {
            target
        };
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
        }
        fs::copy(&resolved.path, &to)
            .map_err(|e| format!("could not copy {}: {e}", to.display()))?;
        let bytes = fs::read(&to).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({
            "path": to,
            "source": resolved.path,
            "version": resolved.version,
            "protocol": resolved.protocol,
            "sha256": makingrest_remote::client::sha256_hex(&bytes),
            "bytes": bytes.len(),
        }))
    })
    .await
}

/// Starts pairing and returns the six-digit code to compare on both screens.
#[tauri::command]
async fn agent_pair_start(state: State<'_, AppState>, endpoint: String) -> Result<Value, String> {
    wbcore_home(&state);
    blocking(move || {
        let attempt =
            makingrest_remote::client::pair_begin(&endpoint).map_err(|e| e.to_string())?;
        let value = serde_json::json!({
            "code": attempt.code,
            "device_id": attempt.challenge.device_id,
            "endpoint": attempt.endpoint,
            "agent_version": attempt.challenge.agent_version,
        });
        agent_pairing().insert(attempt.endpoint.clone(), Arc::new(attempt));
        Ok(value)
    })
    .await
}

/// Confirms the displayed code and waits for the agent-side confirm, then saves pairing.
#[tauri::command]
async fn agent_pair_confirm(state: State<'_, AppState>, endpoint: String) -> Result<Value, String> {
    wbcore_home(&state);
    blocking(move || {
        let key = makingrest_remote::client::normalize_endpoint(&endpoint);
        // The attempt stays listed while the game PC confirms, so its code can still be shown.
        let attempt = agent_pairing()
            .get(&key)
            .cloned()
            .ok_or_else(|| "Start pairing first.".to_string())?;
        let paired = attempt
            .wait_until_paired(Duration::from_secs(120))
            .and_then(|_| attempt.save());
        let mut attempts = agent_pairing();
        if attempts.get(&key).is_some_and(|a| Arc::ptr_eq(a, &attempt)) {
            attempts.remove(&key);
        }
        drop(attempts);
        let pairing = paired.map_err(|e| e.to_string())?;
        Ok(serde_json::json!({
            "paired": true,
            "device_id": pairing.device_id,
            "endpoint": pairing.endpoint,
        }))
    })
    .await
}

/// Removes the pairing on both sides.
#[tauri::command]
async fn agent_unpair(
    state: State<'_, AppState>,
    endpoint: Option<String>,
) -> Result<Value, String> {
    wbcore_home(&state);
    blocking(move || {
        makingrest_remote::client::unpair(endpoint.as_deref()).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({"unpaired": true}))
    })
    .await
}

/// Permanently deletes one stopped run: its run folder, executor folders, and task rows.
#[tauri::command]
async fn delete_run(
    state: State<'_, AppState>,
    id: String,
) -> Result<backend::DeleteRunOut, String> {
    let live = state.live(&id);
    let dir = state.state_dir.clone();
    let run_id = id.clone();
    let out =
        tauri::async_runtime::spawn_blocking(move || backend::delete_run(&dir, &run_id, live))
            .await
            .map_err(|e| e.to_string())??;
    if out.removed {
        state
            .launched
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }
    Ok(out)
}

/// Deletes every stopped run. Live runs are skipped and reported back.
#[tauri::command]
async fn clear_runs(state: State<'_, AppState>) -> Result<backend::ClearRunsOut, String> {
    let dir = state.state_dir.clone();
    let mut candidates = backend::run_ids(&dir);
    for id in state
        .launched
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
    {
        if !candidates.contains(id) {
            candidates.push(id.clone());
        }
    }
    let live: std::collections::HashSet<String> =
        candidates.into_iter().filter(|id| state.live(id)).collect();
    let out = tauri::async_runtime::spawn_blocking(move || {
        backend::clear_runs(&dir, |id| live.contains(id))
    })
    .await
    .map_err(|e| e.to_string())??;
    {
        let mut launched = state.launched.lock().unwrap_or_else(|e| e.into_inner());
        for id in &out.removed {
            launched.remove(id);
        }
    }
    Ok(out)
}

/// Writes a ZIP of recent diagnostics, without anything private, to the path the person
/// chose. It stays on this computer.
#[tauri::command]
async fn export_diagnostics(
    state: State<'_, AppState>,
    path: String,
) -> Result<DiagnosticsOut, String> {
    let dir = state.state_dir.clone();
    let live: std::collections::HashSet<String> = backend::run_ids(&dir)
        .into_iter()
        .take(diagnostics::MAX_RUNS)
        .filter(|id| state.live(id))
        .collect();
    blocking(move || diagnostics::export(&dir, Path::new(&path), |id| live.contains(id))).await
}

/// How far the app's own update is. The window asks again while a step is going on.
#[tauri::command]
fn update_status(state: State<'_, AppState>) -> UpdateStatus {
    state.updater.status()
}

/// Looks at the latest release on GitHub.
#[tauri::command]
async fn update_check(state: State<'_, AppState>) -> Result<UpdateStatus, String> {
    supported()?;
    let updater = state.updater.clone();
    blocking(move || Ok(updater.check())).await
}

#[tauri::command]
fn update_download(state: State<'_, AppState>) -> Result<UpdateStatus, String> {
    supported()?;
    updater::start_download(&state.updater)
}

#[tauri::command]
fn update_cancel(state: State<'_, AppState>) -> UpdateStatus {
    state.updater.cancel()
}

/// Starts the downloaded installer and, once that runs, closes the app so its files can be
/// replaced. The installer shows nothing, and opens MakingRest again when it is done or failed.
#[tauri::command]
async fn update_install(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    supported()?;
    let updater = state.updater.clone();
    blocking(move || updater.install()).await?;
    app.exit(0);
    Ok(())
}

fn supported() -> Result<(), String> {
    if updater::SUPPORTED {
        Ok(())
    } else {
        Err("Only the Windows app can update itself.".into())
    }
}

/// Whether Claude Code is installed and signed in. The window asks again while the setup
/// terminal is open.
#[tauri::command]
async fn claude_status(state: State<'_, AppState>) -> Result<ClaudeSetup, String> {
    let claude = state.claude.clone();
    let (setup, changed) = blocking(move || Ok(claude.status())).await?;
    if changed {
        state.forget_catalog();
    }
    Ok(setup)
}

/// Opens a terminal that installs Claude Code or signs in to it.
#[tauri::command]
async fn claude_setup(state: State<'_, AppState>, step: SetupStep) -> Result<ClaudeSetup, String> {
    let claude = state.claude.clone();
    blocking(move || {
        claude.open(step)?;
        Ok(claude.status().0)
    })
    .await
}

/// Flashes each monitor's number on that monitor.
#[tauri::command]
async fn identify_monitors() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| {
        let mut desktop = makingrest_control::native_desktop().map_err(|e| e.to_string())?;
        desktop
            .identify(std::time::Duration::from_millis(2500))
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn desktop_folder() -> PathBuf {
    paths::desktop_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub fn run_app() {
    let state_dir = paths::default_state_dir().unwrap_or_else(|| PathBuf::from(".makingrest"));
    let updater = Arc::new(Updater::new());
    // How the last update went, and then what it, or one that was never finished, left behind.
    let installing = updater.settle();
    let leftovers = updater.clone();
    std::thread::spawn(move || {
        if installing {
            while leftovers.settle() {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
        leftovers.clean(None);
    });
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState {
            state_dir,
            launched: Mutex::new(HashMap::new()),
            catalog: Mutex::new(None),
            updater,
            claude: Arc::default(),
        })
        .invoke_handler(tauri::generate_handler![
            overview,
            list_runs,
            active_runs,
            run_detail,
            delete_run,
            clear_runs,
            watch_run,
            run_draft,
            screenshot,
            event_data,
            start_run,
            resume_run,
            send_message,
            stop_run,
            set_executor,
            set_planner,
            rename_run,
            compact_run,
            list_windows,
            memory_history,
            memory_add,
            memory_projects,
            memory_games,
            memory_game,
            memory_game_update,
            memory_game_merge,
            memory_fact_update,
            memory_game_brief,
            memory_game_search,
            memory_playbook,
            memory_update,
            memory_wipe,
            memory_set_scope,
            memory_edit,
            memory_merge,
            memory_card,
            memory_save_layout,
            memory_rescan,
            memory_run,
            settings,
            save_settings,
            model_suggestions,
            get_defaults,
            save_defaults,
            save_key,
            remove_key,
            test_key,
            list_models,
            image_preview,
            open_folder,
            list_monitors,
            identify_monitors,
            agent_status,
            agent_copy,
            agent_pair_start,
            agent_pair_confirm,
            agent_unpair,
            readiness,
            export_diagnostics,
            update_status,
            update_check,
            update_download,
            update_cancel,
            update_install,
            claude_status,
            claude_setup,
            menu_templates,
            menu_template_save,
            menu_template_check,
            menu_template_delete,
            menu_template_duplicate,
            runtime_drivers,
            runtime_driver_save,
            runtime_driver_delete,
            menu_ai_chat,
            run_interview,
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Resized(_) = event {
                let minimized = window.is_minimized().unwrap_or(false);
                if MINIMIZED.swap(minimized, std::sync::atomic::Ordering::Relaxed) != minimized {
                    use tauri::Manager;
                    if let Some(view) = window.app_handle().get_webview_window(window.label()) {
                        memory_target(&view, minimized);
                    }
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("MakingRest could not open its window");
}

/// Whether the window was minimized when last seen.
static MINIMIZED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tells WebView2 how much memory the window may keep. While it is minimized nobody sees
/// it, so it is asked to hold as little as it can: it drops caches and lets go of what it
/// does not need, and takes it back when shown again.
#[cfg(windows)]
fn memory_target(view: &tauri::WebviewWindow, low: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
        ICoreWebView2_19,
    };
    use windows_core::Interface;
    let _ = view.with_webview(move |webview| unsafe {
        let Ok(core) = webview.controller().CoreWebView2() else {
            return;
        };
        // An older WebView2 runtime does not have the setting, and is left as it is.
        if let Ok(core) = core.cast::<ICoreWebView2_19>() {
            let level = if low {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
            } else {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
            };
            let _ = core.SetMemoryUsageTargetLevel(level);
        }
    });
}

#[cfg(not(windows))]
fn memory_target(_view: &tauri::WebviewWindow, _low: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waiting_dma_helper_is_reported_with_the_code_already_started() {
        let agent = UnpairedAgent {
            endpoint: "192.168.1.20:43655".into(),
            agent_version: "2.1.0".into(),
            server_fingerprint: "ab".into(),
            identity_changed: false,
        };
        let waiting = |code: Option<&str>| {
            let state = AgentState::AwaitingPairing(agent.clone());
            agent_status_json(state, |_| code.map(str::to_string))
        };
        let shown = waiting(Some("123456"));
        assert_eq!(shown["status"], "awaiting_pairing");
        assert_eq!(shown["reachable"], true);
        assert_eq!(shown["paired"], false);
        assert_eq!(shown["endpoint"], "192.168.1.20:43655");
        assert_eq!(shown["pair_code"], "123456");
        assert!(waiting(None)["pair_code"].is_null());
        let none = agent_status_json(AgentState::NotPaired(None), |_| None);
        assert_eq!(none["status"], "not_installed");
    }

    #[test]
    fn only_the_end_of_a_long_output_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output.txt");
        assert_eq!(output_tail(&path), None);
        fs::write(&path, "short").unwrap();
        assert_eq!(output_tail(&path).as_deref(), Some("short"));

        fs::write(&path, format!("first{}last", "x".repeat(300 * 1024))).unwrap();
        let tail = output_tail(&path).unwrap();
        assert_eq!(tail.len(), 256 * 1024);
        assert!(tail.ends_with("xlast") && !tail.contains("first"));
    }
}
