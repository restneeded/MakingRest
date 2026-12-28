//! What is kept of an executor run that ended without a report: why it stopped, what it
//! was last doing, and where its log is.

use super::*;
use crate::delegate::{ActionStatus, ChildLog, LastAction, LastMessage, Unreported};

/// Most characters kept of why it stopped, and of the call it made last.
const REASON_CHARS: usize = 400;
/// Most characters kept of its last message, and of its last tool answer.
const ACTIVITY_CHARS: usize = 600;

/// The last message and tool call among a run's own events.
#[derive(Default)]
struct Activity {
    /// Whether there were any events at all.
    logged: bool,
    message: Option<LastMessage>,
    action: Option<LastAction>,
    /// The id of the call `action` is about.
    call_id: Value,
}

impl Activity {
    fn add(&mut self, event: &Event) {
        self.logged = true;
        let d = &event.data;
        let step = d["step"].as_u64().unwrap_or(0) as u32;
        match event.kind {
            EventKind::ModelMessage => {
                let text = clip_line(str_arg(d, "text"), ACTIVITY_CHARS);
                if !text.is_empty() {
                    self.message = Some(LastMessage { step, text });
                }
            }
            EventKind::ToolCall => {
                let args: Value = serde_json::from_str(str_arg(d, "arguments")).unwrap_or_default();
                self.call_id = d["id"].clone();
                self.action = Some(LastAction {
                    step,
                    call: clip_line(&describe_call(str_arg(d, "name"), &args), REASON_CHARS),
                    status: ActionStatus::Unanswered,
                    result: None,
                });
            }
            EventKind::ToolResult if d["id"] == self.call_id => {
                if let Some(action) = &mut self.action {
                    action.status = if d["ok"] == true {
                        ActionStatus::Ok
                    } else {
                        ActionStatus::Failed
                    };
                    action.result = Some(clip_line(str_arg(d, "content"), ACTIVITY_CHARS));
                }
            }
            _ => {}
        }
    }
}

/// Whether a run that ended this way left a report for its planner to read.
fn reported(outcome: &str, detail: Option<&str>) -> bool {
    match outcome {
        "verified" | "finished" => true,
        "needs_review" | "stuck" => detail.is_some_and(|d| !d.trim().is_empty()),
        _ => false,
    }
}

impl Supervisor<'_> {
    /// Keeps what an executor run was last doing when it ended without a report. `own_log`
    /// is where a run in its own process logs, None for one inside this process. A log
    /// that cannot be read is said to be missing and does not stop the handoff settling.
    pub(super) fn note_unreported(
        &mut self,
        number: u32,
        outcome: &str,
        detail: Option<&str>,
        own_log: Option<Result<PathBuf, String>>,
    ) {
        if reported(outcome, detail) {
            return;
        }
        let mut activity = Activity::default();
        let mut log = None;
        let own = own_log.is_some();
        if let Some(own_log) = own_log {
            let read = own_log.and_then(|path| {
                if !path.is_file() {
                    return Err(format!("there is no log at {}", path.display()));
                }
                let events = crate::eventlog::read_events(&path)
                    .map_err(|e| format!("{} could not be read: {e}", path.display()))?;
                events.iter().for_each(|e| activity.add(e));
                Ok(ChildLog::Own {
                    path: path.display().to_string(),
                })
            });
            log = Some(read.unwrap_or_else(|why| ChildLog::Missing {
                why: clip_line(&why, REASON_CHARS),
            }));
        }
        // The planner's log has the events of a run inside this process, and copies of
        // those of a run whose own log is gone.
        if !activity.logged {
            let read = ExecutorLog::new(&mut *self.log, number).scan_from(0, &mut |event| {
                activity.add(&event);
                true
            });
            if !own {
                let path = self
                    .settings
                    .run_dir
                    .as_ref()
                    .map(|dir| dir.join("events.jsonl"))
                    .filter(|path| path.is_file());
                log = Some(match (read, path) {
                    (Err(e), _) => ChildLog::Missing {
                        why: clip_line(
                            &format!("the planner's log could not be read: {e}"),
                            REASON_CHARS,
                        ),
                    },
                    (Ok(()), _) if !activity.logged => ChildLog::Missing {
                        why: "it ended before it logged anything".into(),
                    },
                    (Ok(()), None) => ChildLog::Missing {
                        why: "the planner's run has no log file".into(),
                    },
                    (Ok(()), Some(path)) => ChildLog::Planner {
                        path: path.display().to_string(),
                        executor: number,
                    },
                });
            }
        }
        let reason = match detail.map(str::trim).filter(|d| !d.is_empty()) {
            Some(detail) => format!("{outcome}: {detail}"),
            None => outcome.to_string(),
        };
        let delegation = self
            .state
            .delegations
            .iter_mut()
            .find(|d| d.number == number);
        if let (Some(delegation), Some(log)) = (delegation, log) {
            delegation.unreported = Some(Unreported {
                reason: clip_line(&reason, REASON_CHARS),
                message: activity.message,
                action: activity.action,
                log,
            });
        }
    }
}
