//! Handing work to executors: starting them, following them, and settling what they did.

use super::*;
use makingrest_wbcore::profile::phase_recipe;

impl<'a> Supervisor<'a> {
    /// Handles `delegate`: runs the piece of work as an executor run of its own and
    /// answers with its report. Returns an outcome when the person stopped the run.
    pub(super) fn delegate_tool(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<Option<Outcome>, SupervisorError> {
        self.log_call(step, call)?;
        self.take_executor_change()?;
        let mut args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        self.fill_from_refused(DELEGATE_TOOL, &mut args);
        let unpacked = delegate::unpack_task_fields(&mut args);
        self.note_unpacked(&unpacked);
        self.fill_task_from_step(&mut args);
        let mut ask = match delegate::parse_delegate(&args, self.state.plan.len()) {
            Ok(ask) => ask,
            Err(message) => {
                self.keep_refused(DELEGATE_TOOL, args);
                self.answer(step, call, false, &message, json!({}))?;
                return Ok(None);
            }
        };
        self.complete_handoff(&mut ask);
        // With files found for it, one that only reports would be taken for an edit.
        if !reads_only(&ask)
            && let Some(owns) = Self::better_owns(&ask.owns, &ask.task, &ask.actions)
        {
            ask.owns = owns;
        }
        let background = parallel::in_background(&args);
        self.vague_let_through = false;
        if let Some(problem) = self.vague_handoffs(std::slice::from_ref(&ask))
            && let Some(problem) = self.refuse_vague(problem)
        {
            self.keep_refused(DELEGATE_TOOL, args);
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(None);
        }
        self.refused_handoff = None;
        self.state.vague_streak = 0;
        let remaining = self.max_wall().saturating_sub(self.elapsed());
        if remaining.is_zero() {
            self.answer(
                step,
                call,
                false,
                "not run: the run's time budget is used up",
                json!({}),
            )?;
            return Ok(None);
        }
        if background {
            let problem = if self.launcher.is_none() {
                Some("not handed out: this run cannot work in the background. Leave `background` out and wait for the report.".to_string())
            } else if ask.owns.is_empty() && !reads_only(&ask) {
                // Its changes are merged by what it owns.
                self.keep_refused(DELEGATE_TOOL, args);
                Some("not handed out: work in the background that changes files needs `owns`, the files or folders only it changes. When it should only find something out and report, set `kind` to \"outcome\". Send the call again with only that field: the runtime keeps the rest.".to_string())
            } else {
                None
            };
            if let Some(problem) = problem {
                self.answer(step, call, false, &problem, json!({}))?;
                return Ok(None);
            }
            return self.hand_out_batch(step, call, vec![ask], true);
        }
        if let Some(problem) = self.clash_with_jobs(std::slice::from_ref(&ask)) {
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(None);
        }
        // The executor works in the planner's own folder, so its checks are tested there.
        if let Some(problem) = self
            .checks_written_wrong(&ask.checks)
            .or_else(|| self.baseline_problem(&ask.checks, self.ctx, "the working directory"))
        {
            let content = format!("not handed out: {problem} {HAND_OUT_AGAIN}");
            self.answer(step, call, false, &content, json!({}))?;
            return Ok(None);
        }
        if let Some(problem) = self.repeats_a_failure(std::slice::from_ref(&ask)) {
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(None);
        }
        // A handoff the runtime just let through as it was is not sent back again to be
        // split: that only starts the planner's refusals over.
        if !self.vague_let_through
            && let Some(problem) = self.could_go_side_by_side(&ask)
        {
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(None);
        }
        let profile = self.executor_profile(&ask.task);
        if let Some(plan) = self.executor_plan(&ask) {
            ask.task = format!("{}\n\n{plan}", ask.task);
        }
        let beside = self.job_areas();
        if let Some(brief) = self.team_brief(&beside) {
            ask.task = format!("{}\n\n{brief}", ask.task);
        }
        // Its own files keep the executor in its area.
        if !ask.owns.is_empty() {
            ask.task = format!(
                "{}\n\nYour area is: {}. Keep your changes inside it; if the task needs a change elsewhere, make only that one and say so in your report.",
                ask.task,
                ask.owns.join(", ")
            );
        }
        let mut number = self.state.delegations.len() as u32 + 1;
        let mut child_id = format!("{}-x{number}", self.run_id);
        while self.tasks.run(&child_id)?.is_some() {
            number += 1;
            child_id = format!("{}-x{number}", self.run_id);
        }
        let max_steps = self.handoff_budget(ask.max_steps, ask.probe);
        let mut contract =
            GoalContract::new(self.child_goal(&ask), max_steps, remaining.as_secs().max(1));
        for check in &ask.checks {
            contract.add_command(check.clone(), 0);
        }
        self.state.delegations.push(Delegation {
            number,
            run_id: child_id.clone(),
            task: ask.task.clone(),
            step: ask.step,
            owns: ask.owns.clone(),
            executor: self.settings.executor_spec.clone(),
            ..Delegation::default()
        });
        self.state.hands_on_refused = 0;
        self.set_step_status(ask.step, StepStatus::Running, "delegated")?;
        self.save()?;

        // The tracked changes before the handoff, so its report shows only its own.
        let diff_before = if is_git_repo(&self.ctx.workdir) {
            git_diff(&self.ctx.workdir).ok()
        } else {
            None
        };
        let executor: &mut dyn ModelProvider = match self.own_executor.as_deref_mut() {
            Some(own) => own,
            None => match self.executor.as_deref_mut() {
                Some(e) => e,
                None => return Ok(None),
            },
        };
        let window = executor.capabilities().context_window as usize;
        let window = (window > 0).then_some(window);
        let mut settings = self.settings.clone();
        if ask.probe {
            // A probe is read-only even when the planner uses git checkpoints for builds.
            settings.git_checkpoints = false;
        }
        if let Some(wb) = settings.workbench.as_mut().filter(|wb| wb.enabled)
            && profile.is_some()
        {
            wb.profile = profile;
        }
        settings.model_spec = self.settings.executor_spec.clone();
        settings.executor_spec = None;
        settings.judge_spec = None;
        settings.context_window = window;
        settings.compact_at_tokens = compaction_threshold(self.settings.compact_at_tokens, window);
        settings.executor_of = Some(crate::supervisor::ExecutorOf {
            run: self.run_id.clone(),
            number,
            planner: self.settings.model_spec.clone(),
            areas: None,
        });
        // Its own stop switch, in its box in the run folder, so the person can stop this
        // executor and leave the planner going. Stopping the run stops it too.
        let own_stop = self.settings.run_dir.as_deref().map(|dir| {
            let file = inbox::executor_box(dir, number).join(crate::paths::STOP_FILE);
            let _ = std::fs::remove_file(&file);
            file
        });
        let child_stop = match (&self.stop, &own_stop) {
            (Some(stop), Some(file)) => Some(stop.child(file)),
            (None, Some(file)) => Some(StopSignal::new().with_file(file)),
            (stop, None) => stop.clone(),
        };
        // A command it runs is cut short by its own stop as well as the run's.
        let mut child_ctx = self.ctx.clone();
        // What it finds is recorded as its own, not as this run's.
        child_ctx.run_id = Some(child_id.clone());
        child_ctx
            .keep_out
            .extend(beside.into_iter().flat_map(|(_, owns)| owns));
        if let Some(stop) = child_stop.clone() {
            child_ctx.cancel = Some(makingrest_tools::Cancel::new(move || stop.is_stopped()));
        }
        let mut log = ExecutorLog::new(&mut *self.log, number);
        let services = Services {
            model: executor,
            tools: self.tools,
            ctx: &child_ctx,
            log: &mut log,
            tasks: &mut *self.tasks,
            memory: &mut *self.memory,
            desktop: self.desktop.as_deref_mut(),
            judge: None,
            reflector: None,
            stop: child_stop,
            executor: None,
            planner: Some(&mut *self.model),
            launcher: None,
        };
        let result = start_run(services, &child_id, contract, &[], settings);
        // Stopped by its own switch while the run goes on: the person stopped this one.
        let person_stopped = matches!(&result, Ok(r) if matches!(r.outcome, Outcome::Stopped { .. }))
            && !self.stop_requested();
        if let Some(file) = &own_stop {
            let _ = std::fs::remove_file(file);
        }
        let report = match result {
            Ok(report) => report,
            Err(SupervisorError::Setup(message)) => {
                self.note_unreported(number, "not_run", Some(&message), None);
                let mut content = format!("not run: {message}");
                if let Some(unreported) = self.unreported(number) {
                    content.push_str(&format!("\n\n{}", unreported.activity()));
                }
                content.push_str(&format!("\n\n{}", self.child_facts(&child_id)));
                self.finish_delegation(number, "not_run", 0, TokenTotals::default())?;
                self.set_step_status(ask.step, StepStatus::Failed, "delegate failed")?;
                self.answer(step, call, false, &content, json!({"executor": number}))?;
                return Ok(None);
            }
            Err(other) => return Err(other),
        };

        let child_state: RunState = self
            .tasks
            .run(&child_id)?
            .and_then(|r| serde_json::from_value(r.state).ok())
            .unwrap_or_default();
        let checks: Vec<delegate::CheckLine> = self
            .tasks
            .tasks(&child_id)?
            .into_iter()
            .map(|t| delegate::CheckLine {
                passed: t.status == TaskStatus::Verified,
                description: t.description,
                output: t.last_output,
            })
            .collect();
        let changed_checks: Vec<String> = self
            .tasks
            .check_updates(&child_id)?
            .iter()
            .map(CheckUpdate::describe)
            .collect();
        let (changed, diff) = if is_git_repo(&self.ctx.workdir) {
            (
                changed_files(&self.ctx.workdir).ok(),
                git_diff(&self.ctx.workdir)
                    .ok()
                    .map(|after| delegate::diff_since(diff_before.as_deref(), &after)),
            )
        } else {
            (None, None)
        };
        let label = report.outcome.label();
        let done = matches!(
            report.outcome,
            Outcome::Verified { .. } | Outcome::Finished { .. }
        );
        self.note_unreported(number, label, report.outcome.detail(), None);
        let mut content = Report {
            number,
            outcome: label,
            detail: report.outcome.detail(),
            unreported: self.unreported(number),
            steps: report.steps,
            checks: &checks,
            changed_checks: &changed_checks,
            changed: changed.as_deref(),
            diff: diff.as_deref(),
            asked: child_state.planner_questions,
            person: &child_state.person_messages,
        }
        .text();
        content.push_str(&format!("\n\n{}", self.child_facts(&child_id)));
        if person_stopped {
            content.push_str(PERSON_STOPPED);
        }
        for said in &child_state.person_messages {
            self.state.person_messages.push(said.clone());
        }
        let extra = self
            .state
            .person_messages
            .len()
            .saturating_sub(PERSON_MESSAGES_KEPT);
        self.state.person_messages.drain(..extra);
        // What the person told the executor is part of what they want from the whole run.
        if !child_state.person_messages.is_empty() {
            self.stage_follow_up();
        }
        let declined = delegate::declined(label, report.outcome.detail());
        self.note_declined(number, declined);
        self.finish_delegation(number, label, report.steps, child_state.tokens)?;
        self.note_summary(number, report.outcome.detail());
        let status = if done {
            StepStatus::Done
        } else {
            StepStatus::Failed
        };
        self.set_step_status(ask.step, status, label)?;
        // A declined task is not one to look into and split; its report says what to do.
        if !done && !declined && !matches!(report.outcome, Outcome::Stopped { .. }) {
            self.after_failed_handoff(label);
        }
        self.answer(
            step,
            call,
            done,
            &content,
            json!({
                "executor": number,
                "executor_run": child_id,
                "outcome": label,
                "executor_steps": report.steps,
                "tokens": child_state.tokens,
            }),
        )?;
        if self.stop_requested() {
            return Ok(Some(Self::stopped()));
        }
        Ok(None)
    }

    /// The delegate calls of one reply as one side by side handoff, when the reply has two
    /// or more and side by side work is offered. It carries the first call's id. On a run
    /// with the desktop they stay apart and run one after another: only an executor that
    /// `delegate` runs gets the screen, so only one ever has the mouse and keyboard.
    pub(super) fn delegates_together(&self, calls: &[ToolCall]) -> Option<ToolCall> {
        // One for the background is a job of its own, so the calls go out as they come.
        let background = |c: &ToolCall| {
            serde_json::from_str(&c.arguments)
                .is_ok_and(|args: Value| parallel::in_background(&args))
        };
        if self.executor.is_none()
            || self.launcher.is_none()
            || calls
                .iter()
                .any(|c| c.name == DELEGATE_TOOL && background(c))
            || self.desktop.is_some()
            || !is_git_repo(&self.ctx.workdir)
            || !self.specs.iter().any(|s| s.name == PARALLEL_TOOL)
        {
            return None;
        }
        let delegates: Vec<&ToolCall> = calls.iter().filter(|c| c.name == DELEGATE_TOOL).collect();
        if delegates.len() < 2 {
            return None;
        }
        let tasks: Vec<Value> = delegates
            .iter()
            .map(|c| {
                serde_json::from_str::<Value>(&c.arguments)
                    .ok()
                    .filter(Value::is_object)
            })
            .collect::<Option<_>>()?;
        Some(ToolCall {
            id: delegates[0].id.clone(),
            name: PARALLEL_TOOL.into(),
            arguments: json!({ "tasks": tasks }).to_string(),
        })
    }

    /// `delegate_parallel`: two or more executor runs at once, each in its own worktree
    /// and process, merged back into the working tree when all have ended.
    pub(super) fn delegate_parallel_tool(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let mut args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        // Before anything reads `tasks`: some models send the list as a string of JSON.
        parallel::decode_tasks(&mut args);
        self.fill_from_refused(PARALLEL_TOOL, &mut args);
        // A handoff split over several entries is put back together, rather than sent
        // back: a model that split it once tends to send the same split again.
        let mut folded = Vec::new();
        if let Some(tasks) = args.get_mut("tasks").and_then(Value::as_array_mut) {
            folded = delegate::merge_split_tasks(tasks);
        }
        // One task, as sent or once put back together, is a plain handoff. Refusing it
        // sent one model round the same call twenty times.
        if let Some([only]) = args
            .get("tasks")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            && only.is_object()
        {
            if !folded.is_empty() {
                self.pending_notes.push(format!(
                    "The runtime put the entries of your {PARALLEL_TOOL} tasks back together into one handoff and gave it to one executor with delegate. Next time give a handoff its task, owns, detail, actions, and checks in one entry."
                ));
            }
            // The planner chose to hand it out, so it is not sent back to be split.
            let phase = only.get("step").and_then(Value::as_u64).unwrap_or(0) as u32;
            if !self.state.lone_refused.contains(&phase) {
                self.state.lone_refused.push(phase);
            }
            let mut only = only.clone();
            if args["background"] == true {
                only["background"] = json!(true);
            }
            let lone = ToolCall {
                id: call.id.clone(),
                name: DELEGATE_TOOL.into(),
                arguments: only.to_string(),
            };
            return self.delegate_tool(step, &lone);
        }
        self.log_call(step, call)?;
        self.take_executor_change()?;
        if !folded.is_empty() {
            let list: Vec<String> = folded
                .iter()
                .map(|(from, into)| format!("{from} into {into}"))
                .collect();
            self.pending_notes.push(format!(
                "The runtime put entries of your {PARALLEL_TOOL} tasks together that were one handoff split apart ({}). Next time give each handoff its task, owns, detail, actions, and checks in one entry.",
                list.join(", ")
            ));
        }
        // A task for a plan step that does not say what it owns owns the step's area.
        if let Some(tasks) = args.get_mut("tasks").and_then(Value::as_array_mut) {
            let mut unpacked = Vec::new();
            for task in tasks.iter_mut() {
                for key in delegate::unpack_task_fields(task) {
                    if !unpacked.contains(&key) {
                        unpacked.push(key);
                    }
                }
            }
            self.note_unpacked(&unpacked);
            for task in tasks {
                self.fill_task_from_step(task);
                let given = match &task["owns"] {
                    Value::String(text) => !text.trim().is_empty(),
                    Value::Array(items) => !items.is_empty(),
                    _ => false,
                };
                // One that only reports has no files, and none are found for it: with
                // some it would be taken for work that changes them.
                let outcome = task["kind"]
                    .as_str()
                    .is_some_and(|kind| kind.trim() == "outcome");
                if (outcome && !given) || (given && task["owns"].is_string()) {
                    continue;
                }
                let plan_owns = task
                    .get("step")
                    .and_then(Value::as_u64)
                    .and_then(|n| self.state.plan.get((n as usize).wrapping_sub(1)))
                    .map(|s| s.owns.clone())
                    .filter(|o| !o.is_empty());
                if !given && let (Some(owns), Some(task)) = (plan_owns, task.as_object_mut()) {
                    task.insert("owns".into(), json!(owns));
                }
                // Still none, or the whole project: the files the task names. Each task
                // names its file far more often than it gives a usable `owns`.
                let strings = |key: &str| -> Vec<String> {
                    task.get(key)
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                };
                let text = task
                    .get("task")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let (Some(owns), Some(task)) = (
                    Self::better_owns(&strings("owns"), &text, &strings("actions")),
                    task.as_object_mut(),
                ) {
                    task.insert("owns".into(), json!(owns));
                }
            }
        }
        let mut asks = match parallel::parse_parallel(&args, self.state.plan.len()) {
            Ok(asks) => asks,
            Err(mut message) => {
                if (2..=MAX_PARALLEL).contains(&args["tasks"].as_array().map_or(0, Vec::len)) {
                    message.push_str(" Each task's fields go in its place in `tasks`, with {} for a task that needs none: the runtime keeps the rest of this handoff.");
                    self.keep_refused(PARALLEL_TOOL, args);
                }
                self.answer(step, call, false, &message, json!({}))?;
                return Ok(None);
            }
        };
        for ask in &mut asks {
            self.complete_handoff(ask);
        }
        if let Some(problem) = self.vague_handoffs(&asks)
            && let Some(problem) = self.refuse_vague(problem)
        {
            self.keep_refused(PARALLEL_TOOL, args);
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(None);
        }
        self.refused_handoff = None;
        self.state.vague_streak = 0;
        let background = parallel::in_background(&args);
        self.hand_out_batch(step, call, asks, background)
    }

    /// Hands `asks` to executors in their own processes. In the background it answers once
    /// they have started. Otherwise it waits for them, merges what they did, and answers
    /// with their reports.
    fn hand_out_batch(
        &mut self,
        step: u32,
        call: &ToolCall,
        asks: Vec<delegate::DelegateArgs>,
        background: bool,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let mut batch = match self.hand_out(step, call, asks)? {
            HandOut::Out(batch) => batch,
            HandOut::Refused => return Ok(None),
            HandOut::Stopped => return Ok(Some(Self::stopped())),
        };
        // When none could start there is nothing to come back for.
        if background && batch.followers.iter().any(|f| f.error.is_none()) {
            self.start_job(step, call, batch)?;
            return Ok(None);
        }
        self.follow(&mut batch.followers, false)?;
        let settled = self.settle_batch(&batch.base, &batch.followers)?;
        self.remove_trees(step, &settled.numbers)?;
        if let Some(failed) = &settled.failed {
            self.after_failed_handoff(failed);
        }
        self.answer(
            step,
            call,
            settled.all_done,
            &settled.report,
            json!({"executors": settled.numbers, "outcomes": settled.outcomes}),
        )?;
        // Stopped for going over time, the run loop ends the run on its time limit.
        if self.stop_requested() {
            return Ok(Some(Self::stopped()));
        }
        Ok(None)
    }

    /// The profile one executor starts with: this run's own, with the engine its `task`
    /// plainly declares when this run does not know one. `task` is the handoff's own text,
    /// before the plan, the team, or the goal is added to it: those speak of other work.
    fn executor_profile(&self, task: &str) -> Option<makingrest_wbcore::ToolProfile> {
        let profile = self.state.tool_profile.as_ref()?;
        let enabled = self.settings.workbench.as_ref().is_some_and(|w| w.enabled);
        enabled
            .then(|| prompting::with_declared_engine(profile, task))
            .flatten()
            .or_else(|| Some(profile.clone()))
    }

    /// The goal one executor's run gets, with the guidance for its own task's phase last.
    /// It is part of the goal because a run keeps that through refreshes of its profile and
    /// when it is resumed. The guidance names workbench commands, so a run without the
    /// workbench gets none.
    pub(super) fn child_goal(&self, ask: &delegate::DelegateArgs) -> String {
        let goal = delegate::executor_goal(&ask.task, &self.contract.goal, ask.probe);
        let enabled = self.settings.workbench.as_ref().is_some_and(|w| w.enabled);
        match ask.task_phase.filter(|_| enabled) {
            Some(phase) => format!("{goal}\n\n{}", phase_recipe(phase)),
            None => goal,
        }
    }

    /// Gives each of `asks` its own copy of the repository and starts its executor there.
    fn hand_out(
        &mut self,
        step: u32,
        call: &ToolCall,
        asks: Vec<delegate::DelegateArgs>,
    ) -> Result<HandOut, SupervisorError> {
        let Some(launcher) = self.launcher else {
            let content = "not available in this run: use delegate";
            self.answer(step, call, false, content, json!({}))?;
            return Ok(HandOut::Refused);
        };
        let lone = asks.len() == 1;
        let whose = |i: usize| {
            if lone {
                String::new()
            } else {
                format!("Task {}: ", i + 1)
            }
        };
        // What is plainly wrong is told before any copy of the repository is made.
        let wrong: Vec<String> = asks
            .iter()
            .enumerate()
            .filter_map(|(i, ask)| {
                let problem = self.checks_written_wrong(&ask.checks)?;
                Some(format!("{}{problem}", whose(i)))
            })
            .collect();
        if !wrong.is_empty() {
            let content = format!("not handed out: {}\n{HAND_OUT_AGAIN}", wrong.join("\n"));
            self.answer(step, call, false, &content, json!({}))?;
            return Ok(HandOut::Refused);
        }
        if let Some(problem) = self.clash_with_jobs(&asks) {
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(HandOut::Refused);
        }
        if let Some(problem) = self.repeats_a_failure(&asks) {
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(HandOut::Refused);
        }
        if self.elapsed() >= self.max_wall() {
            let content = "not run: the run's time budget is used up";
            self.answer(step, call, false, content, json!({}))?;
            return Ok(HandOut::Refused);
        }
        let workdir = self.ctx.workdir.clone();
        // Without a repository there are no copies, and executors would share a tree that
        // their shell commands write to.
        if !is_git_repo(&workdir)
            && let Err(e) = init_repo(&workdir)
        {
            let content = format!(
                "not run: could not initialize a git repository for isolated parallel work: {e}"
            );
            let why = json!({"reason": "git_init_failed"});
            self.answer(step, call, false, &content, why)?;
            return Ok(HandOut::Refused);
        }
        let started_ms = crate::eventlog::now_ms();
        let prepared = repo_root(&workdir).and_then(|(top, prefix)| {
            let base = snapshot(&workdir, "MakingRest: the tree before parallel handoffs")?;
            Ok((top, prefix, base))
        });
        let (top, prefix, base) = match prepared {
            Ok(prepared) => prepared,
            Err(e) => {
                let content = format!(
                    "not run: {e}. Hand the work out one piece at a time with delegate, without `background`."
                );
                self.answer(step, call, false, &content, json!({}))?;
                return Ok(HandOut::Refused);
            }
        };
        // Absolute, because git makes the worktrees from inside the repository.
        let trees = match &self.settings.run_dir {
            Some(dir) => dir.join("worktrees"),
            None => std::env::temp_dir().join(format!(
                "makingrest-{}-{}-worktrees",
                self.run_id,
                std::process::id()
            )),
        };
        let trees = std::path::absolute(&trees).unwrap_or(trees);
        // Worktrees an earlier session of this run left when it was killed take room
        // and would collide with the new ones.
        self.clear_trees(&top, &trees);

        /// Where one task's executor will work.
        struct Place {
            number: u32,
            run_id: String,
            /// Its worktree.
            tree: PathBuf,
            workdir: PathBuf,
            copied: Result<(), String>,
        }
        let mut places: Vec<Place> = Vec::new();
        for _ in &asks {
            let mut number = (self.state.delegations.len() + places.len()) as u32 + 1;
            let mut run_id = format!("{}-x{number}", self.run_id);
            while self.tasks.run(&run_id)?.is_some()
                || self.state.delegations.iter().any(|d| d.run_id == run_id)
                || places.iter().any(|p| p.run_id == run_id)
            {
                number += 1;
                run_id = format!("{}-x{number}", self.run_id);
            }
            let tree = trees.join(format!("x{number}"));
            places.push(Place {
                number,
                run_id,
                workdir: parallel::workdir_in(&tree, &prefix),
                copied: add_worktree(&top, &tree, &base).map_err(|e| e.to_string()),
                tree,
            });
        }
        // Each task's checks are tested in the copy its executor gets: what passes or runs
        // in the planner's folder may not there, and the other way round.
        let mut wrong = Vec::new();
        for (i, (ask, place)) in asks.iter().zip(&places).enumerate() {
            if self.stop_requested() {
                self.clear_trees(&top, &trees);
                let content = "not run: the run was asked to stop";
                self.answer(step, call, false, content, json!({"stopped": true}))?;
                return Ok(HandOut::Stopped);
            }
            if place.copied.is_err() {
                continue;
            }
            let mut ctx = self.ctx.clone();
            ctx.workdir = place.workdir.clone();
            let copy =
                "this executor's own copy of the repository, which leaves out files git ignores";
            if let Some(problem) = self.baseline_problem(&ask.checks, &ctx, copy) {
                wrong.push(format!("{}{problem}", whose(i)));
            }
        }
        if !wrong.is_empty() {
            self.clear_trees(&top, &trees);
            let content = format!(
                "{}: {}\n{HAND_OUT_AGAIN}",
                if lone {
                    "not handed out"
                } else {
                    "none of the tasks was handed out"
                },
                wrong.join("\n")
            );
            self.answer(step, call, false, &content, json!({}))?;
            return Ok(HandOut::Refused);
        }
        // Testing the checks took some of the time that was left.
        let remaining = self.max_wall().saturating_sub(self.elapsed());

        let mut followers = Vec::new();
        let areas: Vec<(String, Vec<String>)> = asks
            .iter()
            .map(|a| (clip_line(bare_task(&a.task), 80), a.owns.clone()))
            .collect();
        let others = self.job_areas();
        for (index, (mut ask, place)) in asks.into_iter().zip(places).enumerate() {
            let beside: Vec<(String, Vec<String>)> = areas
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != index)
                .map(|(_, a)| a)
                .chain(&others)
                .cloned()
                .collect();
            let profile = self.executor_profile(&ask.task);
            if let Some(plan) = self.executor_plan(&ask) {
                ask.task = format!("{}\n\n{plan}", ask.task);
            }
            if let Some(brief) = self.team_brief(&beside) {
                ask.task = format!("{}\n\n{brief}", ask.task);
            }
            ask.task = format!("{}\n\n{}", ask.task, parallel::area_text(&ask.owns));
            // The others' areas, which its file tools leave alone: told to keep to its
            // own, executors still redid the others' work.
            let mut keep_out: Vec<String> = Vec::new();
            for path in beside.iter().flat_map(|(_, owns)| owns) {
                if !ask.owns.contains(path) && !keep_out.contains(path) {
                    keep_out.push(path.clone());
                }
            }
            self.state.delegations.push(Delegation {
                number: place.number,
                run_id: place.run_id.clone(),
                task: ask.task.clone(),
                step: ask.step,
                worktree: Some(place.tree.to_string_lossy().into_owned()),
                owns: ask.owns.clone(),
                executor: self.settings.executor_spec.clone(),
                ..Delegation::default()
            });
            self.state.hands_on_refused = 0;
            self.set_step_status(ask.step, StepStatus::Running, "delegated side by side")?;
            // Saved before it starts, so a resume knows of every run that may be going.
            self.save()?;
            let started = place.copied.and_then(|()| {
                launcher.launch(&ExecutorLaunch {
                    run_id: place.run_id,
                    number: place.number,
                    parent_run: self.run_id.clone(),
                    goal: self.child_goal(&ask),
                    checks: ask.checks.clone(),
                    max_steps: self.handoff_budget(ask.max_steps, ask.probe),
                    max_secs: remaining.as_secs().max(1),
                    workdir: place.workdir,
                    executor_spec: self.settings.executor_spec.clone(),
                    planner_spec: self.settings.model_spec.clone(),
                    project: self.settings.project.clone(),
                    workbench_mode: self.settings.workbench.as_ref().map(|w| w.mode),
                    game_id: executor_game_id(
                        self.settings.game_id.as_deref(),
                        self.state.game_id.clone(),
                    ),
                    game_dir: self.settings.game_dir.clone(),
                    menu_template: self
                        .settings
                        .workbench
                        .as_ref()
                        .and_then(|w| w.menu_template.clone()),
                    menu_template_snapshot: self
                        .settings
                        .workbench
                        .as_ref()
                        .filter(|w| w.menu_template.is_some())
                        .and(self.settings.run_dir.as_ref())
                        .map(|dir| dir.join("workbench").join("menu.json")),
                    profile,
                    compact_at: self.settings.compact_at_tokens,
                    keep_out,
                    owns: ask.owns.clone(),
                })
            });
            followers.push(Follower::new(place.number, started));
        }
        Ok(HandOut::Out(Batch {
            base,
            started_ms,
            followers,
        }))
    }

    /// Follows executors, copying their events in as they come, until all have ended. When
    /// the run is stopped or well over its time they are asked to stop. `may_leave` comes
    /// back before that instead, when something else needs the planner. Returns whether
    /// all have ended.
    pub(super) fn follow(
        &mut self,
        followers: &mut [Follower],
        may_leave: bool,
    ) -> Result<bool, SupervisorError> {
        loop {
            for follower in followers.iter_mut() {
                follower.poll(&mut *self.log)?;
            }
            self.poll_jobs()?;
            if followers.iter().all(Follower::ended) {
                return Ok(true);
            }
            if may_leave
                && (self.stop_requested()
                    || self.elapsed() >= self.max_wall()
                    || self.person_waits())
            {
                return Ok(false);
            }
            // Each executor has the time left as its own limit. A minute past the
            // planner's budget, one that is still going is stuck.
            let overdue = self.elapsed() > self.max_wall() + Duration::from_secs(60);
            if overdue || self.stop_requested() {
                followers.iter_mut().for_each(Follower::stop);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Whether the person sent a message the planner has not read.
    pub(super) fn person_waits(&self) -> bool {
        self.message_box()
            .is_some_and(|dir| !inbox::pending(&dir).is_empty())
    }

    /// Merges what executors that have ended did, the finished ones first, settles their
    /// handoffs, and writes their report in task order.
    pub(super) fn settle_batch(
        &mut self,
        base: &str,
        followers: &[Follower],
    ) -> Result<Settled, SupervisorError> {
        let workdir = self.ctx.workdir.clone();
        let repo = repo_root(&workdir).map_err(|e| e.to_string());
        let prefix = repo.as_ref().map(|r| r.1.clone()).unwrap_or_default();
        let run_dir = self
            .settings
            .run_dir
            .clone()
            .unwrap_or_else(std::env::temp_dir);
        let runs: Vec<Delegation> = followers
            .iter()
            .map(|f| {
                let known = self.state.delegations.iter().find(|d| d.number == f.number);
                known.cloned().unwrap_or_default()
            })
            .collect();
        let mut order: Vec<usize> = (0..followers.len()).collect();
        order.sort_by_key(|&i| !followers[i].summary.done());
        let mut merges: Vec<(String, String)> =
            vec![(String::new(), String::new()); followers.len()];
        // Changes each one made outside its own files, left out of the working tree, and
        // where their patch was saved.
        let mut left_out: Vec<(Vec<String>, Option<PathBuf>)> =
            vec![(Vec::new(), None); followers.len()];
        for &i in &order {
            let run = &runs[i];
            if followers[i].error.is_some() {
                merges[i].1 = "It did not start, so there is nothing to merge.".into();
                continue;
            }
            let patch = repo.as_ref().map_err(String::clone).and_then(|(top, _)| {
                let tree = Path::new(run.worktree.as_deref().unwrap_or_default());
                snapshot(
                    &parallel::workdir_in(tree, &prefix),
                    "MakingRest: an executor's work",
                )
                .and_then(|done| diff_commits(top, base, &done))
                .map_err(|e| e.to_string())
            });
            // Only its own files go into the working tree: a change to another's files
            // would clash with theirs, and one to files nobody owns was nobody's task.
            // One that owns none was only to report, so nothing of its copy goes in.
            let patch = patch.map(|full| {
                let (mine, rest, strays) = if run.owns.is_empty() {
                    let files = delegate::patch_files(&full)
                        .into_iter()
                        .map(|f| f.strip_prefix(&prefix).map(str::to_string).unwrap_or(f))
                        .collect();
                    (String::new(), full, files)
                } else {
                    delegate::split_patch(&full, &run.owns, &prefix)
                };
                if !strays.is_empty() {
                    let saved = run_dir.join(format!("{}-outside.patch", run.run_id));
                    let kept = std::fs::write(&saved, &rest).is_ok().then_some(saved);
                    left_out[i] = (strays, kept);
                }
                mine
            });
            merges[i] = match patch {
                Err(e) => (
                    String::new(),
                    format!("Its changes could not be read: {e}."),
                ),
                Ok(patch) if patch.trim().is_empty() => {
                    let note = if run.owns.is_empty() && !left_out[i].0.is_empty() {
                        "Nothing was merged."
                    } else {
                        "It changed no files."
                    };
                    (patch, note.into())
                }
                Ok(patch) => {
                    crate::checkmemo::something_changed();
                    let applied = apply_patch(&workdir, &patch);
                    match applied {
                        Ok(()) => (
                            patch,
                            "Its changes were applied to the working tree.".into(),
                        ),
                        // Another executor made the same changes and they were applied first.
                        Err(_) if patch_is_applied(&workdir, &patch) => (
                            patch,
                            "Its changes were already in the working tree: an executor before it in this list made the same ones. Nothing more to apply, and nothing to hand out again.".into(),
                        ),
                        Err(e) => {
                            let saved = run_dir.join(format!("{}.patch", run.run_id));
                            let note = match std::fs::write(&saved, &patch) {
                                Ok(()) => format!("The patch is saved at {}.", saved.display()),
                                Err(_) => "The patch could not be saved.".to_string(),
                            };
                            (
                                patch,
                                format!(
                                    "Its changes could NOT be applied, because the working tree changed under them ({e}). Nothing of it was applied. {note} Hand out a task that makes these changes again on top of the current files."
                                ),
                            )
                        }
                    }
                }
            };
        }

        let lone = followers.len() == 1;
        let mut reports = Vec::new();
        let mut numbers = Vec::new();
        let mut outcomes = Vec::new();
        let mut failed_phases: Vec<u32> = Vec::new();
        for (i, (follower, run)) in followers.iter().zip(&runs).enumerate() {
            let summary = &follower.summary;
            let label = follower.outcome();
            let detail = follower.error.clone().or_else(|| summary.detail.clone());
            let checks: Vec<delegate::CheckLine> =
                summary.checks.iter().map(|(_, c)| c.clone()).collect();
            let (patch, merge) = &merges[i];
            let own_log = follower
                .events
                .clone()
                .ok_or_else(|| "it did not start, so it has no log".to_string());
            self.note_unreported(follower.number, label, detail.as_deref(), Some(own_log));
            let text = Report {
                number: follower.number,
                outcome: label,
                detail: detail.as_deref(),
                unreported: self.unreported(follower.number),
                steps: summary.steps,
                checks: &checks,
                changed_checks: &summary.changed_checks,
                changed: None,
                diff: Some(patch.as_str()),
                asked: summary.asked,
                person: &[],
            }
            .text();
            let (strays, saved) = &left_out[i];
            let saved = saved
                .as_ref()
                .map(|p| format!("; their patch is saved at {}", p.display()))
                .unwrap_or_default();
            let crosswork = if strays.is_empty() {
                String::new()
            } else if run.owns.is_empty() {
                format!(
                    "\nNOT MERGED: it was only to report, but its copy has changed files: {}. They were left out of the working tree{saved}.",
                    strays.join(", ")
                )
            } else {
                self.remember_coupling(&run.owns, strays)?;
                format!(
                    "\nCROSSWORK, NOT MERGED: it changed files outside its area ({}): {}. Those changes were left out of the working tree{saved}. If they are needed, hand them to the executor that owns those files, or in a later handoff that owns them.",
                    run.owns.join(", "),
                    strays.join(", ")
                )
            };
            reports.push(format!(
                "Task{}: {}\n{text}\n{merge}{crosswork}\n\n{}{}",
                if lone {
                    String::new()
                } else {
                    format!(" {}", i + 1)
                },
                clip_line(&run.task, 120),
                self.child_facts(&run.run_id),
                if follower.person_stopped {
                    PERSON_STOPPED
                } else {
                    ""
                }
            ));
            numbers.push(follower.number);
            outcomes.push(label.to_string());
            if label == "not_ended" {
                // Should it be going after all, it is not to go on alone.
                if let Some(launcher) = self.launcher {
                    launcher.stop_run(&run.run_id);
                }
                if self.tasks.run(&run.run_id)?.is_some() {
                    self.tasks.set_run_status(
                        &run.run_id,
                        RunStatus::Stopped,
                        Some("its process ended without finishing the run"),
                    )?;
                }
            }
            self.note_declined(
                follower.number,
                delegate::declined(label, detail.as_deref()),
            );
            self.finish_delegation(follower.number, label, summary.steps, summary.tokens)?;
            self.note_summary(follower.number, summary.detail.as_deref());
            // Several executors may share a phase: it is done only when none failed.
            let status = if summary.done() {
                StepStatus::Done
            } else {
                failed_phases.extend(run.step);
                StepStatus::Failed
            };
            if status == StepStatus::Failed || !run.step.is_some_and(|n| failed_phases.contains(&n))
            {
                self.set_step_status(run.step, status, label)?;
            }
        }
        // One the person stopped is not a failure to look into, nor is a declined one.
        let declined = |f: &Follower| {
            self.state
                .delegations
                .iter()
                .any(|d| d.number == f.number && d.declined)
        };
        let failed = followers
            .iter()
            .find(|f| {
                !f.person_stopped && !matches!(f.outcome(), "verified" | "finished") && !declined(f)
            })
            .map(|f| f.outcome().to_string());
        let reports = reports.join("\n\n---\n\n");
        let report = if lone {
            format!(
                "The executor worked in its own copy of the repository, made when you handed the work out.\n\n{reports}\n\nIt worked and was checked in that copy, without what changed since. Look at the working tree and run the checks before you finish."
            )
        } else {
            format!(
                "{} executor runs worked side by side, each in its own copy of the repository.\n\n{reports}\n\nEach piece was checked in its own copy, not together with the others. Look at the working tree and run the checks before you finish.",
                followers.len()
            )
        };
        Ok(Settled {
            report,
            all_done: followers
                .iter()
                .all(|f| f.error.is_none() && f.summary.done()),
            numbers,
            outcomes,
            failed,
        })
    }

    /// What is kept of executor `number`, when it ended without a report.
    fn unreported(&self, number: u32) -> Option<&delegate::Unreported> {
        let run = self.state.delegations.iter().find(|d| d.number == number)?;
        run.unreported.as_ref()
    }

    fn note_declined(&mut self, number: u32, declined: bool) {
        if let Some(d) = self
            .state
            .delegations
            .iter_mut()
            .find(|d| d.number == number)
        {
            d.declined = declined;
        }
    }

    pub(super) fn finish_delegation(
        &mut self,
        number: u32,
        outcome: &str,
        steps: u32,
        tokens: TokenTotals,
    ) -> Result<(), SupervisorError> {
        if let Some(d) = self
            .state
            .delegations
            .iter_mut()
            .find(|d| d.number == number)
        {
            if d.outcome.is_none()
                && let Some(child) = self.tasks.run(&d.run_id)?
                && let Ok(child) = serde_json::from_value::<RunState>(child.state)
                && let Some(seed) = &child.visual_seed
            {
                self.state.stuck.visual.absorb(seed, &child.stuck.visual);
            }
            d.outcome = Some(outcome.to_string());
            d.steps = steps;
            d.tokens = tokens;
        }
        self.save()
    }

    /// After a kill during a `delegate` call: the executor's run is marked stopped, its
    /// step goes back to pending, and its tokens are counted from the log. The runs of
    /// background jobs are left to `follow_jobs_again`.
    pub(super) fn settle_interrupted_delegation(&mut self) -> Result<(), SupervisorError> {
        let open: Vec<Delegation> = self
            .state
            .delegations
            .iter()
            .filter(|d| d.outcome.is_none())
            .filter(|d| !self.state.jobs.iter().any(|j| j.has(d.number)))
            .cloned()
            .collect();
        for open in open {
            self.settle_one(open)?;
        }
        Ok(())
    }

    fn settle_one(&mut self, open: Delegation) -> Result<(), SupervisorError> {
        if let Some(tree) = &open.worktree {
            // A side by side run is another process, which may outlive the planner's.
            if let Some(launcher) = self.launcher {
                launcher.stop_run(&open.run_id);
            }
            if let Ok((top, _)) = repo_root(&self.ctx.workdir) {
                let _ = remove_worktree(&top, Path::new(tree));
            }
        }
        // One that had already ended keeps its outcome: the kill came after it.
        if self
            .tasks
            .run(&open.run_id)?
            .is_some_and(|r| r.status == RunStatus::Running)
        {
            self.tasks.set_run_status(
                &open.run_id,
                RunStatus::Stopped,
                Some("the planner's run was stopped while this ran"),
            )?;
        }
        let tokens = self
            .tasks
            .run(&open.run_id)?
            .and_then(|r| serde_json::from_value::<RunState>(r.state).ok())
            .map(|s| s.tokens)
            .unwrap_or_default();
        // One in its own process logs in a run folder beside the planner's.
        let own_log = open.worktree.as_ref().map(|_| {
            self.settings
                .run_dir
                .as_deref()
                .and_then(crate::quirks::state_dir_of)
                .map(|state| crate::paths::events_path(state, &open.run_id))
                .ok_or_else(|| "the planner's run has no folder to find its log by".to_string())
        });
        self.note_unreported(
            open.number,
            "interrupted",
            Some("the planner's run was stopped before it got a report"),
            own_log,
        );
        // The call that handed it out is answered as interrupted, without a report.
        if let Some(unreported) = self.unreported(open.number) {
            let note = format!(
                "Executor run {} left no report. Why it stopped: {}\n{}\n\n{}",
                open.number,
                unreported.reason,
                unreported.activity(),
                self.child_facts(&open.run_id)
            );
            self.pending_notes.push(note);
        }
        self.finish_delegation(open.number, "interrupted", 0, tokens)?;
        self.set_step_status(open.step, StepStatus::Pending, "interrupted")?;
        Ok(())
    }
}
