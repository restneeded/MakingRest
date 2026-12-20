//! Agent-side approval: which window the person allowed input and launch to touch.

use makingrest_control::{Action, Desktop};
use makingrest_wbcore::TypedFailure;
use std::collections::HashSet;

#[derive(Debug, Default)]
pub struct ApprovalState {
    approved_window: Option<u64>,
    launched_pids: HashSet<u32>,
}

impl ApprovalState {
    pub fn approve(&mut self, window: u64) {
        self.approved_window = Some(window);
    }

    pub fn clear(&mut self) {
        self.approved_window = None;
    }

    pub fn approved_window(&self) -> Option<u64> {
        self.approved_window
    }

    pub fn require_window(&self) -> Result<u64, TypedFailure> {
        self.approved_window.ok_or_else(|| {
            TypedFailure::new(
                "ApprovalRequired",
                "no window is approved for input, focus, close, or launch on the game machine",
                "approve a window in the agent installer or send ApproveWindow (makingrest-wb agent approve --window <id>)",
            )
        })
    }

    /// Checks a focused/closed window is the approved one.
    pub fn check_window(&self, window: u64) -> Result<(), TypedFailure> {
        let approved = self.require_window()?;
        if window != approved {
            return Err(TypedFailure::new(
                "OutsideApprovedWindow",
                format!("window {window} is not the approved window {approved}"),
                "approve this window on the game machine first",
            ));
        }
        Ok(())
    }

    /// Checks every point an input action touches lies inside the approved window.
    pub fn check_action(
        &self,
        desktop: &mut dyn Desktop,
        action: &Action,
    ) -> Result<(), TypedFailure> {
        let approved = self.require_window()?;
        let windows = desktop.windows().map_err(|e| {
            TypedFailure::new(
                "AgentDesktopFailed",
                format!("could not list windows while checking approval: {e}"),
                "check the agent's desktop session",
            )
        })?;
        let Some(window) = windows.into_iter().find(|w| w.id == approved) else {
            return Err(TypedFailure::new(
                "ApprovedWindowGone",
                format!("approved window {approved} is not visible"),
                "approve another window on the game machine",
            ));
        };
        for (x, y) in action.points() {
            if !window.bounds.contains(x, y) {
                return Err(TypedFailure::new(
                    "OutsideApprovedWindow",
                    format!(
                        "input at ({x},{y}) is outside approved window {} bounds",
                        window.title
                    ),
                    "move the input inside the approved window, or approve the whole desktop window",
                ));
            }
        }
        Ok(())
    }

    pub fn record_launch(&mut self, pid: u32) {
        self.launched_pids.insert(pid);
    }

    pub fn check_kill(&self, pid: u32) -> Result<(), TypedFailure> {
        self.require_window()?;
        if !self.launched_pids.contains(&pid) {
            return Err(TypedFailure::new(
                "NotLaunchedByAgent",
                format!("pid {pid} was not launched by this agent"),
                "kill a pid returned by `makingrest-wb launch`",
            ));
        }
        Ok(())
    }
}
