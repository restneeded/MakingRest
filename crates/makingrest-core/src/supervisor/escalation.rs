//! Getting a stuck run moving again: the escalation ladder, planner advice, and rollback.

use super::*;

impl<'a> Supervisor<'a> {
    pub(super) fn after_step(&mut self, step: u32) -> Result<Option<Outcome>, SupervisorError> {
        if step.is_multiple_of(CONSOLIDATE_EVERY) {
            self.consolidate()?;
        }
        if self.memory.uncurated_weight(&self.run_id)? >= makingrest_memory::EARLY_CURATION_WEIGHT {
            self.curate_now("the candidates weigh enough")?;
        }
        if self.contract.criteria.is_empty() {
            return Ok(None);
        }
        let tree = self.workdir_tree();
        let screen = self
            .desktop
            .as_deref_mut()
            .and_then(DesktopSession::probe_hash);
        let learned = std::mem::take(&mut self.step_learned);
        self.state
            .stuck
            .note_step(&tree, screen.as_deref(), learned);
        let criterion = self.current_criterion()?;
        match self
            .state
            .stuck
            .check(step, criterion, &self.settings.stuck)
        {
            // An executor's steps are bounded by its budget, and its planner checks in when
            // they are used. The cap on steps per check is set for whole runs (25 when stuck
            // early), so it only ended executors long before their budget.
            Some(StuckSignal::TooManySteps { .. }) if self.settings.executor_of.is_some() => {
                Ok(None)
            }
            Some(signal) => self.climb(step, signal),
            None => Ok(None),
        }
    }

    /// Takes the next rung of the escalation ladder.
    fn climb(
        &mut self,
        step: u32,
        signal: StuckSignal,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let criterion = self.current_criterion()?;
        if self.state.ladder.fresh_context_open {
            // Stuck again after a fresh start: starting over did not help, which is worth
            // remembering as a failed path.
            self.state.ladder.fresh_context_open = false;
            self.record_path_failure(criterion, "a fresh context restart")?;
        }
        let rung = if self.planner.is_some() {
            self.state.ladder.climb_on(&EXECUTOR_LADDER)
        } else {
            self.state.ladder.climb()
        };
        let number = self.state.ladder.taken;
        self.state.stuck.cool_down(step, &self.settings.stuck);
        // An executor is not ended by the runtime alone: its planner checks in first.
        if rung == Rung::Stop
            && self.settings.executor_of.is_some()
            && let Some(detail) = self.stuck_check_in(step, &signal)?
        {
            self.event(
                EventKind::Stuck,
                json!({
                    "step": step,
                    "signal": signal.label(),
                    "description": signal.to_string(),
                    "rung": "planner_check_in",
                    "rung_number": number,
                    "detail": detail,
                }),
            )?;
            return Ok(None);
        }
        let detail = match rung {
            Rung::Consult => self.rung_consult(&signal)?,
            Rung::Forbid => self.rung_forbid(&signal)?,
            Rung::TryAnother => {
                let tried: Vec<String> = self
                    .state
                    .recent
                    .iter()
                    .rev()
                    .take(6)
                    .map(|a| format!("- {}", a.description))
                    .collect();
                self.pending_notes.push(format!(
                    "The run still looks stuck: {signal}. Stop repeating what you have been doing. Say in one sentence why the last attempts did not work, then try a clearly different approach.\nRecent actions, newest first:\n{}",
                    tried.join("\n")
                ));
                "asked for a different approach".to_string()
            }
            Rung::FreshContext => {
                self.fresh_context(&format!("the run was stuck: {signal}"))?;
                "cleared the conversation and restarted from a short brief".to_string()
            }
            Rung::Rollback => self.rung_rollback(&signal)?,
            Rung::AskPlanner => self.rung_ask_planner(step, &signal)?,
            Rung::Stop => self.stuck_report(&signal)?,
        };
        // What the ledger shows about the shape of the loop, which is more useful than the
        // signal alone: it says which way out applies to this particular loop.
        let patterns = self.loop_patterns(criterion);
        if !patterns.is_empty() && rung != Rung::Stop {
            self.pending_notes.push(format!(
                "What the runtime can see about this loop:\n{}",
                pattern_advice(&patterns)
            ));
            let names: Vec<&str> = patterns.iter().map(Pattern::label).collect();
            self.event(
                EventKind::Memory,
                json!({"step": step, "action": "loop_patterns", "patterns": names}),
            )?;
        }
        self.event(
            EventKind::Stuck,
            json!({
                "step": step,
                "signal": signal.label(),
                "description": signal.to_string(),
                "rung": rung.label(),
                "rung_number": number,
                "detail": detail,
            }),
        )?;
        if rung == Rung::Stop {
            return Ok(Some(Outcome::Stuck { report: detail }));
        }
        Ok(None)
    }

    /// The loop shapes the ledger shows for the check the run is on.
    fn loop_patterns(&self, criterion: u32) -> Vec<Pattern> {
        detect_patterns(
            &self.state.ledger,
            criterion,
            self.state.stuck.unchanged_steps(),
        )
    }

    /// Asks the planner model for help with one call and no tools, so everything it needs
    /// goes in the question: the task, recent actions, open failures, and the diff.
    /// Returns its answer, or `None` when the call failed or came back empty. Either way
    /// an `Advice` event records it.
    pub(super) fn consult_planner(
        &mut self,
        step: u32,
        why: &str,
        question: Option<&str>,
        purpose: &str,
    ) -> Result<Option<String>, SupervisorError> {
        if self.planner.is_none() {
            return Ok(None);
        }
        let recent: Vec<String> = self
            .state
            .recent
            .iter()
            .rev()
            .take(8)
            .map(|a| {
                let how = if a.ok { "ok" } else { "failed" };
                format!("{} ({how})", a.description)
            })
            .collect();
        let mut failures = Vec::new();
        let open: Vec<(String, u64)> = self
            .state
            .open_failures
            .iter()
            .rev()
            .take(3)
            .map(|f| (f.key.clone(), f.seq))
            .collect();
        for (key, seq) in open {
            let error = self
                .log
                .first_from(seq)?
                .and_then(|e| {
                    ["content", "output"]
                        .iter()
                        .find_map(|k| e.data[*k].as_str().map(str::to_string))
                })
                .unwrap_or_default();
            let error = error.split_whitespace().collect::<Vec<_>>().join(" ");
            failures.push(format!("{key}: {}", tail(&error, 600)));
        }
        let (changed, diff) = if is_git_repo(&self.ctx.workdir) {
            (
                changed_files(&self.ctx.workdir).ok(),
                git_diff(&self.ctx.workdir).ok(),
            )
        } else {
            (None, None)
        };
        let plan: Vec<String> = self
            .state
            .plan
            .iter()
            .enumerate()
            .map(|(index, s)| format!("{}. {} [{}]", index + 1, s.title, s.status.as_str()))
            .collect();
        let prompt = delegate::Consult {
            goal: &self.contract.goal,
            why,
            question,
            plan: &plan,
            recent: &recent,
            failures: &failures,
            changed: changed.as_deref(),
            diff: diff.as_deref(),
        }
        .prompt();
        let request = ModelRequest {
            messages: vec![Message::user(prompt)],
            tools: Vec::new(),
        };
        let budget = Budget {
            max_steps: self.contract.max_steps,
            max_wall: self.max_wall(),
        };
        let signals: Vec<StopSignal> = self
            .stop
            .iter()
            .cloned()
            .chain(self.desktop.as_deref().map(|d| d.stop_signal().clone()))
            .collect();
        let stop = move || signals.iter().any(StopSignal::is_stopped);
        let model = self
            .settings
            .executor_of
            .as_ref()
            .and_then(|e| e.planner.clone());
        let Some(planner) = self.planner.as_deref_mut() else {
            return Ok(None);
        };
        let price = planner.capabilities().price;
        // Streamed like every other model call. A reply sent whole goes quiet while the
        // planner thinks, and a long quiet is what providers and proxies cut off as a
        // timeout. Streaming also shows the answer being written.
        let mut draft = Draft::new(self.settings.run_dir.as_deref(), step)
            .for_executor(self.settings.executor_of.as_ref().map(|e| e.number))
            .consulting();
        let reply = complete_with_retry(
            planner,
            &request,
            &mut *self.log,
            step,
            self.session_start,
            budget,
            &stop,
            Some(&mut draft),
        )?;
        drop(draft);
        match reply {
            Ok(response) => {
                let answer = response.message.text().trim().to_string();
                self.event(
                    EventKind::Advice,
                    json!({
                        "step": step,
                        "why": why,
                        "purpose": purpose,
                        "question": question,
                        "answer": answer,
                        "model": model,
                        "usage": response.usage.map(|u| json!({
                            "prompt_tokens": u.prompt_tokens,
                            "completion_tokens": u.completion_tokens,
                            "cached_tokens": u.cached_tokens,
                            "cost_micros": u.cost_at(price),
                        })),
                    }),
                )?;
                Ok((!answer.is_empty()).then_some(answer))
            }
            Err(error) => {
                self.event(
                    EventKind::Advice,
                    json!({
                        "step": step,
                        "why": why,
                        "purpose": purpose,
                        "question": question,
                        "model": model,
                        "error": error.to_string(),
                    }),
                )?;
                Ok(None)
            }
        }
    }

    /// The executor's `ask_planner` tool.
    pub(super) fn ask_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let question = args["question"].as_str().map(str::trim).unwrap_or("");
        if question.is_empty() {
            self.answer(
                step,
                call,
                false,
                "ask_planner needs a question.",
                json!({}),
            )?;
            return Ok(());
        }
        if self.state.planner_questions >= PLANNER_QUESTIONS {
            let content = format!(
                "You have asked the planner {PLANNER_QUESTIONS} questions, the most for this task. Decide for yourself, and say in your summary what you were unsure of: the planner reads it."
            );
            self.answer(step, call, false, &content, json!({}))?;
            return Ok(());
        }
        let question = question.to_string();
        match self.consult_planner(
            step,
            "the executor asked a question",
            Some(&question),
            "question",
        )? {
            Some(answer) => {
                self.state.planner_questions += 1;
                let content = delegate::advice_note("your question", &answer);
                let asked = self.state.planner_questions;
                self.answer(step, call, true, &content, json!({"asked": asked}))?;
            }
            None => {
                self.answer(
                    step,
                    call,
                    false,
                    "The planner could not answer just now. Decide for yourself, and say in your summary what you were unsure of.",
                    json!({}),
                )?;
            }
        }
        Ok(())
    }

    /// The executor's ladder asks the planner before trying another way on its own.
    fn rung_ask_planner(
        &mut self,
        step: u32,
        signal: &StuckSignal,
    ) -> Result<String, SupervisorError> {
        // Memory first: it is free, and its note goes to the executor with the advice.
        let consulted = self.rung_consult(signal)?;
        let why = format!("the executor looks stuck: {signal}");
        match self.consult_planner(step, &why, None, "stuck")? {
            Some(answer) => {
                self.pending_notes.push(format!(
                    "The runtime also asked the planner, which knows the whole goal. Follow its advice unless what you see says it is wrong.\n{}",
                    delegate::advice_note("you looked stuck", &answer)
                ));
                Ok(format!("{consulted}, then asked the planner"))
            }
            None => {
                self.pending_notes.push(
                    "Stop repeating what you have been doing. Say in one sentence why the last attempts did not work, then try a clearly different approach.".to_string()
                );
                Ok(format!(
                    "{consulted}; the planner could not answer, so asked for a different approach"
                ))
            }
        }
    }

    /// Before the stuck ladder ends an executor's run, its planner checks in, as it does at
    /// the end of the step budget. It may let the executor go on with its word on what to
    /// do differently, up to `STUCK_CHECK_INS` times; the next time the executor looks
    /// stuck it is asked again. Returns what happened when the run goes on.
    fn stuck_check_in(
        &mut self,
        step: u32,
        signal: &StuckSignal,
    ) -> Result<Option<String>, SupervisorError> {
        if self.planner.is_none() {
            return Ok(None);
        }
        if self.state.stuck_check_ins >= STUCK_CHECK_INS {
            self.event(
                EventKind::Memory,
                json!({
                    "step": step,
                    "action": "stuck_check_in",
                    "go_on": false,
                    "by_planner": false,
                    "detail": format!("The planner already let it go on {STUCK_CHECK_INS} times after it looked stuck, and it is stuck again, so its run ends."),
                }),
            )?;
            return Ok(None);
        }
        let why = format!(
            "The executor looks stuck: {signal}. It has had memory's notes, your advice, and a push to try another way, and its run is about to end. Check in on it: decide whether it can still finish this task. Start your reply with CONTINUE or STOP. With CONTINUE, say in a sentence or two exactly what it should do differently; you may also give it a number of steps, such as CONTINUE 10. With STOP, say why: its run ends, and you get its report to hand out the rest as narrower work."
        );
        let answer = self.consult_planner(step, &why, None, "stuck_check_in")?;
        let (verdict, named, guidance) =
            answer.as_deref().map_or((None, None, None), read_check_in);
        let go_on = verdict == Some(true);
        let detail = match verdict {
            Some(true) => {
                "The planner checked in and let it go on with new directions.".to_string()
            }
            Some(false) => "The planner checked in and stopped it.".to_string(),
            None if answer.is_some() => {
                "The planner's answer said neither CONTINUE nor STOP, so its run ends.".to_string()
            }
            None => "The planner could not answer, so its run ends.".to_string(),
        };
        let mut steps = 0;
        if go_on && let Some(named) = named {
            let named = named.clamp(delegate::MIN_CHECK_IN_STEPS, delegate::MAX_HANDOFF_STEPS);
            steps = named.saturating_sub(self.steps_left());
            self.contract.max_steps += steps;
            let stored = serde_json::to_value(&self.contract)
                .map_err(|e| SupervisorError::Setup(e.to_string()))?;
            self.tasks.save_contract(&self.run_id, &stored)?;
        }
        self.event(
            EventKind::Memory,
            json!({
                "step": step,
                "action": "stuck_check_in",
                "go_on": go_on,
                "by_planner": verdict.is_some(),
                "steps": steps,
                "limit": self.contract.max_steps,
                "detail": detail,
            }),
        )?;
        if !go_on {
            return Ok(None);
        }
        self.state.stuck_check_ins += 1;
        // The next time it looks stuck, the ladder comes back here.
        self.state.ladder.taken = self.state.ladder.taken.saturating_sub(1);
        self.pending_notes.push(match guidance {
            Some(g) => format!(
                "Your planner checked in because you looked stuck ({signal}) and lets you go on. Stop what you have been doing and do this instead: {g}"
            ),
            None => format!(
                "Your planner checked in because you looked stuck ({signal}) and lets you go on. Stop repeating what you have been doing; say in one sentence why it did not work, then take a clearly different approach."
            ),
        });
        Ok(Some(detail))
    }

    fn rung_consult(&mut self, signal: &StuckSignal) -> Result<String, SupervisorError> {
        let open = signal
            .fingerprint()
            .and_then(|fp| {
                self.state
                    .open_failures
                    .iter()
                    .find(|f| f.fingerprint == fp)
            })
            .or(self.state.open_failures.last())
            .cloned();
        let action = ActionDescriptor {
            kind: ActionKind::Verifier,
            summary: match &open {
                Some(o) => format!("{} {}", self.memory_focus(), o.key),
                None => self.memory_focus().to_string(),
            },
            fingerprint: open
                .as_ref()
                .map(|o| Fingerprint::from_normalized(o.fingerprint.clone())),
            scope: self.scope.clone(),
            platform: self.platform,
            repeated: true,
        };
        let briefing = self.memory.before_action(&action)?;
        let found = briefing.items.len();
        let budget = self.settings.memory.budgets.stuck;
        let rendered = self
            .state
            .budget
            .render(&briefing, BRIEFING_HEADER, budget, BRIEF_RECORDS);
        let text = if rendered.is_empty() {
            "Memory has nothing on this beyond what you have already seen."
        } else {
            rendered.text.as_str()
        };
        let note = format!(
            "The run looks stuck: {signal}. The runtime checked memory for anything that helps.\n{text}"
        );
        self.note_injection(InjectionPhase::Stuck, &note, &rendered.rows)?;
        self.pending_notes.push(note);
        let step = self.steps;
        self.state
            .shown
            .extend(rendered.rows.iter().map(|(id, _)| (id.0, step)));
        if let Some(open) = open
            && !briefing.is_empty()
        {
            self.consult = Some((open.key, briefing));
        }
        Ok(format!("consulted memory and found {found} records"))
    }

    fn rung_forbid(&mut self, signal: &StuckSignal) -> Result<String, SupervisorError> {
        for record in self.memory.forbidding_records(&self.scope, self.platform)? {
            let Some(fix) = &record.body.attempted_fix else {
                continue;
            };
            for attempt in parse_attempts(fix) {
                if let Some(key) = attempt.key
                    && !self.state.forbidden.iter().any(|f| f.key == key)
                {
                    self.state.forbidden.push(Forbidden {
                        key,
                        description: attempt.description,
                        record: record.id.0,
                    });
                }
            }
        }
        if self.state.forbidden.is_empty() {
            self.pending_notes.push(format!(
                "The run still looks stuck: {signal}. Memory is not yet confident that any approach tried so far fails, so nothing is refused. Look at the failure output again before the next change."
            ));
            return Ok("nothing confident enough to forbid".into());
        }
        let list: Vec<String> = self
            .state
            .forbidden
            .iter()
            .map(|f| format!("- {} (memory #{})", f.description, f.record))
            .collect();
        self.pending_notes.push(format!(
            "The run still looks stuck: {signal}. Memory is confident these approaches do not work, so the runtime will refuse exact repeats of them:\n{}",
            list.join("\n")
        ));
        Ok(format!("forbade {} approaches", self.state.forbidden.len()))
    }

    fn rung_rollback(&mut self, signal: &StuckSignal) -> Result<String, SupervisorError> {
        let workdir = self.ctx.workdir.clone();
        let commit = if self.settings.git_checkpoints && is_git_repo(&workdir) {
            self.tasks
                .checkpoints(&self.run_id)?
                .into_iter()
                .rev()
                .find_map(|c| c.git_commit)
        } else {
            None
        };
        let Some(commit) = commit else {
            self.pending_notes.push(format!(
                "The run still looks stuck: {signal}. Rolling back needs git checkpoints, which are off for this run, so the working directory was left as it is."
            ));
            return Ok("skipped: no git checkpoint to roll back to".into());
        };
        crate::checkmemo::something_changed();
        if let Err(e) = rollback_to(&workdir, &commit) {
            self.pending_notes.push(format!(
                "The run still looks stuck: {signal}. Rolling back to the last checkpoint failed: {e}"
            ));
            return Ok(format!("rollback failed: {e}"));
        }
        let criterion = self.current_criterion()?;
        self.record_path_failure(criterion, "the changes since the last checkpoint")?;
        for open in &mut self.state.open_failures {
            open.attempts.clear();
        }
        let short: String = commit.chars().take(10).collect();
        self.fresh_context(&format!(
            "the run was stuck ({signal}), so the working directory was rolled back to checkpoint commit {short}"
        ))?;
        Ok(format!("rolled back to {short}"))
    }

    /// Remembers that a whole line of work did not get a check to pass.
    fn record_path_failure(&mut self, criterion: u32, path: &str) -> Result<(), SupervisorError> {
        let tried: Vec<Attempt> = self
            .state
            .open_failures
            .iter()
            .flat_map(|f| f.attempts.iter().map(to_attempt))
            .collect();
        let target = format!("check #{criterion} after {path}");
        let seq = self.log.len().saturating_sub(1);
        let body = RecordBody {
            kind: RecordKind::Failure,
            source: Source::Runtime,
            scope: self.scope.clone(),
            platforms: vec![self.platform],
            fingerprint: Some(no_effect_fingerprint(ActionKind::Verifier, &target)),
            context: target,
            error: None,
            note: redact(&format!(
                "Working on \"{}\", {path} did not get check #{criterion} to pass.",
                clip_line(self.memory_focus(), 200)
            ))
            .as_str()
            .to_string(),
            attempted_fix: (!tried.is_empty()).then(|| format_attempts(&tried)),
            outcome: if tried.is_empty() {
                FixOutcome::Untried
            } else {
                FixOutcome::Failed
            },
            evidence: self.run_evidence(seq),
            linked: self
                .state
                .open_failures
                .iter()
                .map(|f| RecordId(f.record))
                .collect(),
            meta: RecordMeta::new(Origin::NoEffect),
        };
        let id = self.memory.record(body)?;
        self.event(
            EventKind::Memory,
            json!({"step": self.steps, "action": "path_failed", "record": id.0, "path": path}),
        )?;
        Ok(())
    }

    fn stuck_report(&self, signal: &StuckSignal) -> Result<String, SupervisorError> {
        let mut report = format!(
            "Stopped because the run is stuck: {signal}.\nGoal: {}\n",
            self.contract.goal
        );
        for task in self.tasks.tasks(&self.run_id)? {
            if task.status == TaskStatus::Open {
                report.push_str(&format!(
                    "Check #{} still fails: {} (failed {} times)\n",
                    task.id, task.description, task.attempts
                ));
                if let Some(out) = &task.last_output {
                    report.push_str(&format!("Last output:\n{}\n", tail(out, 800)));
                }
            }
        }
        let records: Vec<String> = self
            .state
            .open_failures
            .iter()
            .map(|f| format!("#{} ({})", f.record, f.key))
            .collect();
        if !records.is_empty() {
            report.push_str(&format!("Memory records: {}\n", records.join(", ")));
        }
        if let Some(desktop) = self.desktop.as_deref() {
            match (desktop.last_hash(), desktop.last_file()) {
                (Some(hash), Some(file)) => report.push_str(&format!(
                    "Screen: last capture {} (hash {hash}).\n",
                    file.display()
                )),
                (Some(hash), None) => report.push_str(&format!("Screen hash: {hash}.\n")),
                _ => {}
            }
        }
        report.push_str(&format!(
            "See them with `makingrest memory --run {0}`. Fix the cause or change the checks, then continue with `makingrest resume --run {0}`.",
            self.run_id
        ));
        Ok(report)
    }
}
