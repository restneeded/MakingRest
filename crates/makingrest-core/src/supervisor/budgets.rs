//! A run's limits: step budgets, planner check-ins, and disk use, with handoff guidance.

use super::*;

impl<'a> Supervisor<'a> {
    /// How this planner hands work out, for its reminders.
    /// What a model is told when it tries to drive the screen from a script: which tools
    /// do that here, or that it has no screen and must say so instead.
    pub(super) fn screen_script_refusal(&self, why: &str) -> String {
        let way = match self.desktop.as_deref() {
            Some(d) if d.allow_control() => {
                "Use your desktop tools instead: screenshot and ui_tree to look; click, type_text, press_key, scroll, drag, and desktop_batch to act; focus_window and wait_for_screen; open_app to start a program you built and open_browser for a web page. They act only inside the windows the person approved."
            }
            Some(_) => {
                "Use your desktop tools to look: screenshot and ui_tree. This run may not use the mouse or keyboard, so do not try to; say in your report, or when you finish, that the work needs a run with control allowed."
            }
            None => {
                "You have no desktop tools here, and must not reach the screen another way. Do the parts that need no screen, and say in your report, or when you finish, which parts need the screen."
            }
        };
        format!(
            "refused: {why}. Scripts and commands that drive the mouse, the keyboard, windows, or the screen are never run. {way}"
        )
    }

    pub(super) fn handoff_tools(&self) -> String {
        if self.specs.iter().any(|s| s.name == PARALLEL_TOOL) {
            format!(
                "{PARALLEL_TOOL} for two or more pieces at once, each to its own executor, or {DELEGATE_TOOL} for one"
            )
        } else {
            format!("{DELEGATE_TOOL}, one piece to one executor")
        }
    }

    /// The steps an executor gets before its planner checks in on it: the configured
    /// number, or more when the planner gave the handoff more. Never fewer.
    pub(super) fn handoff_budget(&self, asked: Option<u32>, probe: bool) -> u32 {
        if probe {
            return asked.unwrap_or(6).clamp(1, 6);
        }
        let floor = self
            .settings
            .executor_max_steps
            .unwrap_or(DEFAULT_EXECUTOR_STEPS);
        asked
            .map_or(floor, |asked| asked.max(floor))
            .clamp(1, delegate::MAX_HANDOFF_STEPS)
    }

    /// Steps left in the whole run's budget.
    pub(super) fn steps_left(&self) -> u32 {
        self.contract.max_steps.saturating_sub(self.steps)
    }

    /// Tells the model when three quarters of the step budget is used and when three
    /// steps are left, once each, so it wraps up on purpose instead of being cut off. An
    /// executor is asked for a handoff the planner can pick up from.
    pub(super) fn warn_budget(&mut self) {
        let max = self.contract.max_steps;
        if max < 8 {
            return;
        }
        // The step being started counts as used.
        let left = self.steps_left() + 1;
        let quarter = max.div_ceil(4);
        let executor = self.settings.executor_of.is_some();
        let note = if left == BUDGET_LAST_STEPS {
            if executor {
                format!(
                    "Step budget: {left} steps left, this one included. Then your planner checks in on what you have done and decides whether you keep going, so keep to your plan and mark the steps you finish."
                )
            } else {
                format!(
                    "Step budget: {left} steps left, this one included. Finish now: call finish with what is done and what is left."
                )
            }
        } else if left == quarter
            && quarter > BUDGET_LAST_STEPS
            && !self.state.budget_extended
            && !executor
        {
            format!(
                "Step budget: {} of {max} steps used. Finish this piece within the {left} left; skip anything it does not need.",
                max - left
            )
        } else {
            return;
        };
        if self.state.budget_warned.contains(&left) {
            return;
        }
        self.state.budget_warned.push(left);
        self.pending_notes.push(note);
    }

    /// When an executor run reaches its step budget, its planner checks in: it reads what
    /// the executor has done and decides whether it can keep going on its own. Each yes
    /// gives it another stretch of steps with the planner's word on what to finish; a no
    /// ends the run, and the planner gets its report. Without an answer from the planner,
    /// a run still making progress gets one stretch. True when the budget grew.
    pub(super) fn check_in(&mut self) -> Result<bool, SupervisorError> {
        if self.settings.executor_of.is_none() {
            return Ok(false);
        }
        if self.state.first_budget == 0 {
            self.state.first_budget = self.contract.max_steps;
        }
        let fallback = (self.state.first_budget / 2).max(delegate::MIN_CHECK_IN_STEPS);
        let used = self.steps;
        let why = format!(
            "The executor has used the {used} steps you gave it for this task{}. Check in on it: decide whether it can keep going on its own. Start your reply with CONTINUE and the number of steps it gets next, such as CONTINUE 20, or with STOP. With CONTINUE, say in a sentence or two what it should finish next; it gets at least {}, and without a number {fallback}. With STOP, say why: its run ends, and you get its report to hand out the rest as narrower work.",
            match self.state.check_ins {
                0 => String::new(),
                n => format!(
                    ", after {n} check-in{} that let it go on",
                    if n == 1 { "" } else { "s" }
                ),
            },
            delegate::MIN_CHECK_IN_STEPS
        );
        let step = self.steps;
        let answer = self.consult_planner(step, &why, None, "check_in")?;
        let (verdict, named, guidance) =
            answer.as_deref().map_or((None, None, None), read_check_in);
        let stretch = named
            .filter(|_| verdict == Some(true))
            .unwrap_or(fallback)
            .clamp(delegate::MIN_CHECK_IN_STEPS, delegate::MAX_HANDOFF_STEPS);
        let progressing = !self.state.budget_extended
            && self.state.last_progress != 0
            && self.steps.saturating_sub(self.state.last_progress) <= PROGRESS_WINDOW;
        // No clear word from the planner: a run still making progress gets one stretch.
        let go_on = verdict.unwrap_or(progressing);
        let unclear = if answer.is_some() {
            "The planner's answer said neither CONTINUE nor STOP"
        } else {
            "The planner could not answer"
        };
        let detail = match (verdict, go_on) {
            (Some(true), _) => {
                format!("After {used} steps the planner checked in and gave it {stretch} more.")
            }
            (Some(false), _) => {
                format!("After {used} steps the planner checked in and stopped it.")
            }
            (None, true) => format!(
                "After {used} steps: {unclear}, so the runtime gave it {stretch} more, since its last steps made progress."
            ),
            (None, false) => format!(
                "After {used} steps: {unclear}, and its last steps made no progress, so its run ends."
            ),
        };
        self.event(
            EventKind::Memory,
            json!({
                "step": self.steps,
                "action": "check_in",
                "go_on": go_on,
                "by_planner": verdict.is_some(),
                "steps": if go_on { stretch } else { 0 },
                "used": used,
                "limit": if go_on { self.contract.max_steps + stretch } else { self.contract.max_steps },
                "detail": detail,
            }),
        )?;
        if !go_on {
            return Ok(false);
        }
        self.contract.max_steps += stretch;
        let stored = serde_json::to_value(&self.contract)
            .map_err(|e| SupervisorError::Setup(e.to_string()))?;
        self.tasks.save_contract(&self.run_id, &stored)?;
        self.state.check_ins += 1;
        self.state.budget_extended = true;
        self.state.budget_warned.clear();
        self.pending_notes.push(match guidance {
            Some(g) => format!(
                "Step budget: your planner checked in and gives you {stretch} more steps. It says: {g}"
            ),
            None => format!(
                "Step budget: you have {stretch} more steps, since the last steps made progress. Finish your plan; do not start anything outside it."
            ),
        });
        Ok(true)
    }

    /// Measures how much the run has added to the working folder, every
    /// `DISK_CHECK_EVERY` steps. Past the warning, the model is told once, with the
    /// biggest files written since the run started; past the limit, the run is paused.
    pub(super) fn check_disk(&mut self) -> Result<Option<Outcome>, SupervisorError> {
        let budget = self.settings.disk;
        if budget.warn_bytes == 0 && budget.stop_bytes == 0 {
            return Ok(None);
        }
        let workdir = self.ctx.workdir.clone();
        let Some((start, since_ms)) = self.state.disk_start else {
            let (_, bytes) = tree_size(&workdir, DISK_FILES_MAX);
            self.state.disk_start = Some((bytes, crate::eventlog::now_ms()));
            return Ok(None);
        };
        if !self.steps.is_multiple_of(DISK_CHECK_EVERY) {
            return Ok(None);
        }
        let (_, bytes) = tree_size(&workdir, DISK_FILES_MAX);
        let added = bytes.saturating_sub(start);
        let over_stop = budget.stop_bytes > 0 && added >= budget.stop_bytes;
        let over_warn = budget.warn_bytes > 0 && added >= budget.warn_bytes;
        if !over_stop && (!over_warn || self.state.disk_warned) {
            return Ok(None);
        }
        let since = UNIX_EPOCH + Duration::from_millis(since_ms);
        let biggest: Vec<String> = largest_since(&workdir, since, 5, DISK_FILES_MAX)
            .into_iter()
            .map(|(path, size)| format!("{path} ({})", human_bytes(size)))
            .collect();
        let listed = if biggest.is_empty() {
            String::new()
        } else {
            format!(
                " The biggest files written since it started: {}.",
                biggest.join(", ")
            )
        };
        self.event(
            EventKind::Memory,
            json!({"step": self.steps, "action": "disk_budget", "added_bytes": added, "stopped": over_stop}),
        )?;
        if over_stop {
            return Ok(Some(Outcome::Stopped {
                reason: format!(
                    "the run has added {} to the working folder, past the limit of {}.{listed} Make room, or raise disk_stop_gb under [run], then resume.",
                    human_bytes(added),
                    human_bytes(budget.stop_bytes)
                ),
            }));
        }
        self.state.disk_warned = true;
        self.pending_notes.push(format!(
            "Disk: this run has added {} to the working folder.{listed} Write only what the goal needs, keep big outputs small or delete them when done, and do not repeat large dumps or captures. The run is paused at {}.",
            human_bytes(added),
            human_bytes(budget.stop_bytes)
        ));
        Ok(None)
    }
}
