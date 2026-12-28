//! The plan: setting it, marking its steps, and keeping it true to the work.

use super::*;

impl<'a> Supervisor<'a> {
    /// Handles `update_plan`: replaces the plan and logs it.
    pub(super) fn plan_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        match delegate::parse_plan(&args) {
            Ok(plan) => {
                let side_by_side = self.specs.iter().any(|s| s.name == PARALLEL_TOOL);
                let brief = args
                    .get("brief")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|b| !b.is_empty())
                    .map_or_else(|| self.state.plan_brief.clone(), str::to_string);
                let mut content = format!("The plan has {} phases.", plan.len());
                for warning in self.coupling_warnings(&plan) {
                    content.push_str(&format!(" Warning: {warning}."));
                }
                let lone = Self::lone_plan(&plan);
                if !lone && brief.chars().count() < delegate::MIN_PLAN_BRIEF_CHARS {
                    content.push_str(" Add `brief` before you hand out work: what every executor is told first about the project, its layout, its conventions, and what the areas share.");
                }
                content.push_str(if lone {
                    " Hand it out with delegate, with its own `owns`, `detail`, `actions`, and checks."
                } else if side_by_side {
                    " Carry out a phase by splitting it into pieces that own separate files and handing them all out in one delegate_parallel call, each with its own `owns`, `detail`, `actions`, and checks."
                } else {
                    " Carry out a phase by handing it out with its own `owns`, `detail`, `actions`, and checks."
                });
                if delegate::visual_goal(&self.contract.goal) {
                    for added in added_steps(&self.state.plan, &plan) {
                        let body = format!("{}\n{}", added.detail, added.actions.join("\n"));
                        self.state.stuck.visual.replanned(&added.title, &body);
                    }
                }
                self.state.plan = plan;
                self.state.plan_brief = brief.chars().take(PLAN_BRIEF_CHARS).collect();
                self.event(
                    EventKind::Plan,
                    delegate::plan_event(&self.state.plan, "planner"),
                )?;
                self.answer(step, call, true, &content, json!({}))?;
            }
            Err(message) => {
                self.answer(step, call, false, &message, json!({}))?;
            }
        }
        Ok(())
    }

    /// Ticks an executor's plan off as it works, so the person sees it move even when the
    /// executor does not mark it: a step whose named files have all been changed is
    /// done, and the first step not settled is the one running. The executor's own marks
    /// win: a step it marked is not touched again here.
    /// The files the open steps of an executor's plan name, with a hash of each as it is
    /// now ("missing" when it does not exist), so a command's changes to them can be seen.
    pub(super) fn plan_file_hashes(&self) -> Vec<(String, String)> {
        if self.settings.executor_of.is_none() {
            return Vec::new();
        }
        let mut out: Vec<(String, String)> = Vec::new();
        for step in &self.state.plan {
            if !matches!(step.status, StepStatus::Pending | StepStatus::Running) {
                continue;
            }
            for file in delegate::action_files(&step.title) {
                if out.len() >= PLAN_FILES_WATCHED || out.iter().any(|(f, _)| *f == file) {
                    continue;
                }
                let Ok(path) = resolve_in_workdir(&self.ctx.workdir, &file) else {
                    continue;
                };
                if path.is_dir() {
                    continue;
                }
                out.push((file, file_hash(&path).unwrap_or_else(|| "missing".into())));
            }
        }
        out
    }

    /// Ticks the plan for the files in `before` that a command changed.
    pub(super) fn tick_plan_files(
        &mut self,
        before: &[(String, String)],
    ) -> Result<(), SupervisorError> {
        let changed: Vec<&String> = before
            .iter()
            .filter(|(file, hash)| {
                let now = resolve_in_workdir(&self.ctx.workdir, file)
                    .ok()
                    .and_then(|p| file_hash(&p))
                    .unwrap_or_else(|| "missing".into());
                now != *hash
            })
            .map(|(file, _)| file)
            .collect();
        let Some((last, rest)) = changed.split_last() else {
            return Ok(());
        };
        for file in rest {
            let file = delegate::norm_path(file);
            if !self.state.plan_changed.contains(&file) {
                self.state.plan_changed.push(file);
            }
        }
        let last = (*last).clone();
        self.tick_plan(&last)
    }

    pub(super) fn tick_plan(&mut self, path: &str) -> Result<(), SupervisorError> {
        if self.settings.executor_of.is_none() || self.state.plan.is_empty() {
            return Ok(());
        }
        let changed = delegate::norm_path(path);
        if !self.state.plan_changed.contains(&changed) {
            self.state.plan_changed.push(changed);
        }
        let before = self.state.plan.clone();
        for step in &mut self.state.plan {
            if !matches!(step.status, StepStatus::Pending | StepStatus::Running) {
                continue;
            }
            let files = delegate::action_files(&step.title);
            if !files.is_empty()
                && files.iter().all(|f| {
                    self.state
                        .plan_changed
                        .iter()
                        .any(|c| delegate::same_file(c, f))
                })
            {
                step.status = StepStatus::Done;
            }
        }
        self.point_plan();
        if self.state.plan != before {
            self.event(
                EventKind::Plan,
                delegate::plan_event(&self.state.plan, "progress"),
            )?;
        }
        Ok(())
    }

    /// Keeps an executor's plan true to where it is: after a few replies with no mark, it
    /// is shown its plan as the person sees it and asked to mark the step it is on.
    pub(super) fn remind_to_mark(&mut self, marked: bool) {
        if self.settings.executor_of.is_none() || self.state.plan.is_empty() {
            return;
        }
        if marked || self.state.plan.iter().all(|s| s.settled()) {
            self.state.replies_since_mark = 0;
            return;
        }
        self.state.replies_since_mark += 1;
        if self.state.replies_since_mark < MARK_REMINDER {
            return;
        }
        self.state.replies_since_mark = 0;
        let mut text = String::from("Your plan, as the person watching sees it now:");
        for (index, step) in self.state.plan.iter().enumerate() {
            text.push_str(&format!(
                "\n{}. {} [{}]",
                index + 1,
                step.title,
                step.status.as_str()
            ));
        }
        text.push_str(&format!(
            "\nIf that is not where you are, call {} alongside your next call: the steps you finished as done, and the step you are on as running. Marking a later step settles the ones before it as done.",
            delegate::MARK_TOOL
        ));
        self.pending_notes.push(text);
    }

    /// Marks the first step that is not settled as the one running, and no other.
    fn point_plan(&mut self) {
        let mut first = true;
        for step in &mut self.state.plan {
            match step.status {
                StepStatus::Pending | StepStatus::Running if first => {
                    step.status = StepStatus::Running;
                    first = false;
                }
                StepStatus::Running => step.status = StepStatus::Pending,
                _ => {}
            }
        }
    }

    /// At the end of an executor's run, its plan shows how it ended: all done when the
    /// run finished or passed its checks, and the step it was on failed otherwise.
    pub(super) fn settle_plan(&mut self, outcome: &Outcome) -> Result<(), SupervisorError> {
        if self.settings.executor_of.is_none() || self.state.plan.is_empty() {
            return Ok(());
        }
        let done = matches!(outcome, Outcome::Verified { .. } | Outcome::Finished { .. });
        let before = self.state.plan.clone();
        for step in &mut self.state.plan {
            match step.status {
                StepStatus::Pending | StepStatus::Running if done => step.status = StepStatus::Done,
                StepStatus::Running => step.status = StepStatus::Failed,
                _ => {}
            }
        }
        if self.state.plan != before {
            self.event(
                EventKind::Plan,
                delegate::plan_event(&self.state.plan, "ended"),
            )?;
        }
        Ok(())
    }

    /// Handles `mark_step`: an executor marks steps of its own plan.
    pub(super) fn mark_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let status = match args.get("status").and_then(Value::as_str) {
            None => Some(StepStatus::Done),
            Some(text) => StepStatus::parse(text),
        };
        let mut numbers: Vec<u32> = args
            .get("steps")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_u64)
                    .map(|n| n as u32)
                    .collect()
            })
            .unwrap_or_default();
        numbers.extend(args.get("step").and_then(Value::as_u64).map(|n| n as u32));
        let len = self.state.plan.len();
        let problem = if len == 0 {
            Some("you have no plan to mark: your task came without one".to_string())
        } else if status.is_none() {
            Some("status is one of done, failed, skipped, running, or pending".to_string())
        } else if numbers.is_empty() {
            Some("give `steps`, the step numbers to mark".to_string())
        } else {
            numbers
                .iter()
                .find(|&&n| n == 0 || n as usize > len)
                .map(|n| format!("your plan has steps 1 to {len}, not {n}"))
        };
        if let Some(problem) = problem {
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(());
        }
        let status = status.unwrap_or(StepStatus::Done);
        // The plan is worked in order, so a step marked as reached settles the earlier
        // ones still open as done: an executor that marks only where it is keeps the
        // whole plan right.
        let forward = matches!(
            status,
            StepStatus::Done | StepStatus::Running | StepStatus::Skipped
        );
        let first = numbers.iter().copied().min().unwrap_or(1) as usize - 1;
        for (index, step) in self.state.plan.iter_mut().enumerate() {
            if numbers.contains(&(index as u32 + 1)) {
                step.status = status;
            } else if forward
                && index < first
                && matches!(step.status, StepStatus::Pending | StepStatus::Running)
            {
                step.status = StepStatus::Done;
            } else if status == StepStatus::Running && step.status == StepStatus::Running {
                step.status = StepStatus::Pending;
            }
        }
        if status != StepStatus::Running {
            self.point_plan();
        }
        self.event(
            EventKind::Plan,
            delegate::plan_event(&self.state.plan, "executor"),
        )?;
        let done = self.state.plan.iter().filter(|s| s.settled()).count();
        let content = format!("Marked. {done} of {len} steps of your plan are settled.");
        self.answer(step, call, true, &content, json!({}))?;
        Ok(())
    }

    pub(super) fn set_step_status(
        &mut self,
        number: Option<u32>,
        status: StepStatus,
        why: &str,
    ) -> Result<(), SupervisorError> {
        let Some(index) = number.map(|n| n as usize - 1) else {
            return Ok(());
        };
        let Some(step) = self.state.plan.get_mut(index) else {
            return Ok(());
        };
        step.status = status;
        self.event(EventKind::Plan, delegate::plan_event(&self.state.plan, why))?;
        Ok(())
    }
}
