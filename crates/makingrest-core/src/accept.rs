//! The person taking a run as it is, without the proof the finish audit wants.

use crate::eventlog::{EventKind, EventLog};
use crate::inbox;
use crate::replay::replay;
use crate::supervisor::SupervisorError;
use makingrest_goal::{LedgerItem, RequirementStatus, RunStatus, TaskStore};
use makingrest_models::Message;
use serde_json::json;
use std::path::Path;

const NOTE: &str = "the person accepted it without proof";

/// Ends a run as finished on the person's word. What was not proven is marked as accepted
/// by them, so the ledger still tells it from what was. Returns those requirements.
///
/// This is the only way a run that is not an executor's becomes finished, and nothing the
/// model can call leads here.
pub fn accept_run(
    tasks: &mut TaskStore,
    log: &mut dyn EventLog,
    run_id: &str,
    run_dir: &Path,
) -> Result<Vec<LedgerItem>, SupervisorError> {
    let refuse = |why: String| Err(SupervisorError::Setup(why));
    let Some(run) = tasks.run(run_id)? else {
        return refuse(format!("the task store has no run `{run_id}`"));
    };
    if inbox::is_live(run_dir) {
        return refuse(format!(
            "run `{run_id}` is running right now. Stop it with `makingrest stop` first."
        ));
    }
    match run.status {
        RunStatus::Verified => return refuse(format!("run `{run_id}` is already verified")),
        RunStatus::Finished => return refuse(format!("run `{run_id}` is already accepted")),
        _ => {}
    }
    let _live = inbox::mark_live(Some(run_dir));
    let open: Vec<LedgerItem> = tasks
        .requirements(run_id)?
        .into_iter()
        .filter(|item| item.status == RequirementStatus::Open)
        .collect();
    let items: Vec<_> = open
        .iter()
        .map(|item| {
            json!({
                "id": item.requirement.id,
                "status": RequirementStatus::Accepted.as_str(),
                "note": NOTE,
            })
        })
        .collect();
    log.append(
        EventKind::Requirements,
        json!({"action": "accepted", "accepted_by": "person", "items": items}),
    )?;
    for item in &open {
        tasks.set_requirement(
            run_id,
            item.requirement.id,
            RequirementStatus::Accepted,
            Some(NOTE),
            None,
        )?;
    }
    let done = replay(&log.read_from(0)?, &Message::system(""));
    let detail = match run.detail.as_deref() {
        Some(before) if !before.is_empty() => format!("Accepted by the person.\n\n{before}"),
        _ => "Accepted by the person.".to_string(),
    };
    log.append(
        EventKind::RunEnded,
        json!({
            "end": RunStatus::Finished.as_str(),
            "detail": detail,
            "steps": done.steps,
            "tool_calls": done.tool_calls,
            "elapsed_ms": done.elapsed.as_millis() as u64,
            "accepted_by": "person",
        }),
    )?;
    tasks.set_run_status(run_id, RunStatus::Finished, Some(&detail))?;
    Ok(open)
}
