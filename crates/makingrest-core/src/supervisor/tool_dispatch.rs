//! Running an ordinary tool call and recording how it went: recent actions, failures, and fixes.

use super::*;

impl<'a> Supervisor<'a> {
    pub(super) fn run_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let key = approach_key(&call.name, &args);
        let description = describe_call(&call.name, &args);
        let criterion = self.current_criterion()?;

        // The planner never does hands-on work: it may call only the tools it was offered,
        // and the shell only for commands that only read, or for a project program it
        // declares `read_only`. Everything else, including the file and desktop tools it
        // was not given, is refused.
        let planner = self.executor.is_some();
        let command = str_arg(&args, "command");
        let declared = args["read_only"].as_bool();
        let shell_refusal = if planner && call.name == "shell" && !is_read_only_command(command) {
            check_declared_read_only(command, &self.ctx.workdir, declared).err()
        } else {
            None
        };
        let writing_workbench = call.name == "workbench" && !planner_workbench_read_only(&args);
        let offered = self.specs.iter().any(|s| s.name == call.name);
        if planner && (!offered || shell_refusal.is_some() || writing_workbench) {
            self.state.hands_on_refused += 1;
            let what = if let (Some(why), Some(true)) = (shell_refusal, declared) {
                format!("`read_only` does not cover that command: {why}")
            } else if shell_refusal.is_some() || writing_workbench {
                "that command changes things or runs the project".to_string()
            } else {
                format!("`{}` is not one of your tools", call.name)
            };
            let inspect = if self.specs.iter().any(|s| s.name == "workbench") {
                " the read-only `workbench` commands and re_* tools,"
            } else {
                ""
            };
            let content = format!(
                "refused: {what}. You are the planner and never do hands-on work; every such call is refused. Hand it to an executor: {}. Your own tools only plan, read, and check: update_plan, read_file, the shell for commands that only read (Get-Content, Select-String, git status, git diff, git log),{inspect} verify, memory, web research, and finish.",
                self.handoff_tools()
            );
            if self.state.hands_on_refused >= HANDS_ON_REMINDER {
                self.state.hands_on_refused = 0;
                self.pending_notes.push(format!(
                    "Stop trying to do the work yourself: your last {HANDS_ON_REMINDER} hands-on calls were refused, and every one will be. Your next call should hand that work out: {}. Give each executor `task`, `owns`, `detail`, `actions`, and `checks`; then read its report and check its work.",
                    self.handoff_tools()
                ));
            }
            self.answer(step, call, false, &content, json!({"refused": true}))?;
            return Ok(());
        }

        // The screen is reached through the desktop tools, which act only inside the
        // windows the person approved. A command that drives the mouse, keyboard, or
        // windows itself, or runs a script that does, is refused before it runs.
        if call.name == "shell" {
            let command = str_arg(&args, "command");
            let git = command
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("git ");
            if !git
                && !is_read_only_command(command)
                && let Some(why) = crate::desktop::drives_the_screen(command, &self.ctx.workdir)
            {
                let content = self.screen_script_refusal(&why);
                self.answer(
                    step,
                    call,
                    false,
                    &content,
                    json!({"refused": true, "screen_script": why}),
                )?;
                self.remember(step, key, description, false);
                return Ok(());
            }
        }

        // Another heap offset guess for a visual input whose guesses keep failing is
        // refused, though it is a different command each time.
        let visual_probe = if delegate::visual_goal(&self.contract.goal) {
            crate::stuck::VisualProbe::of(&call.name, &args, &self.reply_text)
        } else {
            None
        };
        if let Some(probe) = &visual_probe
            && let Some(content) = self.state.stuck.visual.refusal(probe)
        {
            self.event(
                EventKind::Memory,
                json!({
                    "step": step,
                    "action": "visual_probe_refused",
                    "reason": "DATA_MISSING",
                    "context": description,
                }),
            )?;
            self.answer(
                step,
                call,
                false,
                &content,
                json!({"refused": true, "visual_probe": true}),
            )?;
            self.state.stuck.note_repeat(step, criterion);
            self.remember(step, key, description, false);
            return Ok(());
        }

        // An identical repeat of an action this run has already tried twice without it
        // working is refused here, before it costs a step. This is the loop breaker: it
        // does not wait for the stuck signals, which need several steps to notice.
        if let Some(refusal) = self.state.ledger.refusal(&key) {
            let content = refusal.message(&description);
            self.event(
                EventKind::Memory,
                json!({
                    "step": step,
                    "action": "repeat_refused",
                    "reason": refusal.kind.as_str(),
                    "tries": refusal.tries,
                    "record": refusal.record,
                    "context": description,
                }),
            )?;
            self.answer(
                step,
                call,
                false,
                &content,
                json!({"refused": true, "repeat": true, "record": refusal.record}),
            )?;
            self.state.ledger.note(
                &key,
                &description,
                criterion,
                step,
                AttemptVerdict::Failed,
                refusal.fingerprint.as_deref(),
                refusal.record,
                None,
            );
            self.state.stuck.note_repeat(step, criterion);
            self.remember(step, key, description, false);
            return Ok(());
        }

        if let Some(f) = self.state.forbidden.iter().find(|f| f.key == key).cloned() {
            let content = format!(
                "refused: memory record #{} is confident that `{}` does not fix this. Try a clearly different approach.",
                f.record, f.description
            );
            self.answer(
                step,
                call,
                false,
                &content,
                json!({"refused": true, "record": f.record}),
            )?;
            self.remember(step, key, description, false);
            return Ok(());
        }

        let on_desktop = self
            .desktop
            .as_deref()
            .is_some_and(|d| d.handles(&call.name));
        let kind = if on_desktop {
            DesktopSession::is_action(&call.name).then_some(ActionKind::Desktop)
        } else {
            classify(&call.name, &args)
        };
        let repeated = self.state.recent.iter().any(|a| a.key == key);
        // A command that only reads changes nothing, so there is nothing to warn about.
        let reads_only = call.name == "shell" && is_read_only_command(str_arg(&args, "command"));
        let risky = !reads_only
            && matches!(
                kind,
                Some(ActionKind::Edit | ActionKind::Command | ActionKind::Desktop)
            );
        let first_touch = match args.get("path").and_then(Value::as_str) {
            Some(path) if !path.trim().is_empty() => self.touch_path(path)?,
            _ => false,
        };
        let mut briefing = Briefing::default();
        if kind.is_some() && (risky || repeated) {
            let query = self.memory_query(
                description.clone(),
                self.predicted_fingerprint(&description)?,
            );
            briefing = memory_glue::without_echoes(
                self.memory.briefing(&query)?,
                &self.done_actions(&description),
            );
            briefing.items.retain(|item| bears_on(item, &description));
            self.show_briefing(
                &briefing,
                &format!(
                    "Memory briefing for `{}`:",
                    flatten(&description, HEADING_CHARS)
                ),
            )?;
        } else if first_touch {
            let mut query = self.memory_query(description.clone(), None);
            query.paths_alone = true;
            let shown = memory_glue::without_echoes(
                self.memory.briefing(&query)?,
                &self.done_actions(&description),
            );
            self.show_briefing(
                &shown,
                &format!(
                    "Memory briefing for `{}`:",
                    flatten(&description, HEADING_CHARS)
                ),
            )?;
        }

        // A command that only reads cannot change the folder, so it is not walked.
        let before = if reads_only {
            None
        } else {
            self.probe(&call.name, &args, kind)
        };
        // A command can change the files an executor's plan names as well as an edit can:
        // a formatter, a generator, a script. Their state before it runs tells afterwards
        // which steps it moved on.
        let plan_files = if kind == Some(ActionKind::Command) && !reads_only {
            self.plan_file_hashes()
        } else {
            Vec::new()
        };
        // Anything but a look moves the check verdicts kept so far out of date.
        if crate::checkmemo::changes_state(&call.name, reads_only) {
            crate::checkmemo::something_changed();
        }
        let (result, image, extra) = if on_desktop {
            let object = if args.is_object() {
                args.clone()
            } else {
                json!({})
            };
            let desktop = self.desktop.as_deref_mut().expect("checked above");
            let reply = desktop.call(&call.name, &object);
            let result = if reply.ok {
                makingrest_tools::ToolResult::ok(reply.content.clone())
            } else {
                makingrest_tools::ToolResult::error(reply.content.clone())
            };
            (result, reply.image, reply.extra)
        } else {
            let result = match self.prefetched.remove(&call.id) {
                Some(result) => result,
                None => {
                    // The active game can change during the run, so each call gets the current one.
                    let mut call_ctx = self.ctx.clone();
                    call_ctx.game_id = self.state.game_id.clone();
                    self.tools.call(&call_ctx, &call.name, &call.arguments)
                }
            };
            (result, None, json!({}))
        };
        if !result.ok && !on_desktop && self.stop_requested() {
            // The stop cut the call short. That says nothing about the action, so it is
            // not written to memory or the ledger as a failure.
            self.answer(step, call, false, &result.content, json!({"stopped": true}))?;
            return Ok(());
        }
        // A probe or workbench session call may have established the game target. Pick it
        // up before this action is captured so recipe commands are linked to the game.
        self.follow_target()?;
        if crate::checkmemo::changes_state(&call.name, reads_only) {
            crate::checkmemo::something_changed();
        }
        let after = if reads_only {
            None
        } else {
            self.probe(&call.name, &args, kind)
        };
        let changed = matches!((&before, &after), (Some(a), Some(b)) if a != b);
        if result.ok && changed {
            self.state.last_progress = step;
            if let Some(path) = args.get("path").and_then(Value::as_str) {
                self.tick_plan(path)?;
            }
        }
        self.tick_plan_files(&plan_files)?;
        if let Some(hash) = extra["screen_hash"].as_str() {
            self.step_screen = Some(hash.to_string());
        } else if kind == Some(ActionKind::Desktop) && after.is_some() {
            self.step_screen = after.clone();
        }
        // What went wrong, for memory and the ledger, without the window shown after it.
        let said = if on_desktop {
            crate::desktop::error_part(&result.content)
        } else {
            &result.content
        };
        let refused = extra["refused"] == true;
        let unchanged = self.unchanged_read(step, call, &result);
        let shown = unchanged.as_deref().unwrap_or(&result.content);
        let seq = self.answer(step, call, result.ok, shown, extra.clone())?;
        // A successful action the run has not taken before brings new information, which
        // is progress even when nothing on disk or on screen changes (reading, surveying).
        // Waiting on a job repeats one call, so a read of a job is judged by what it
        // returned: once the job has ended and its output is read, more reads are not news.
        if result.ok {
            self.step_learned |= if call.name == "job_output" {
                job_moved(&result.content)
                    || self
                        .seen_actions
                        .insert(format!("job_output: {}", result.content))
            } else {
                self.seen_actions.insert(key.clone())
            };
        }
        if kind == Some(ActionKind::Desktop) || refused || extra["stopped"] == true {
            self.event(
                EventKind::Desktop,
                json!({
                    "step": step,
                    "tool": call.name,
                    "action": description,
                    "ok": result.ok,
                    "refused": refused,
                    "stopped": extra["stopped"] == true,
                    "reason": extra["reason"],
                    "screen_changed": match (&before, &after) {
                        (Some(a), Some(b)) => json!(a != b),
                        _ => Value::Null,
                    },
                }),
            )?;
        }
        if let Some(image) = image {
            self.pending_images.push(image);
        }

        let failed = !result.ok && kind.is_some();
        // An edit that left the file as it was, or a desktop action after which the
        // window looks the same, had no effect.
        let no_effect = result.ok
            && match kind {
                Some(ActionKind::Edit) => !changed,
                Some(ActionKind::Desktop) => before.is_some() && after.is_some() && !changed,
                _ => false,
            };
        let observed = if failed {
            let program = if call.name == "shell" {
                program_of(str_arg(&args, "command"))
            } else {
                call.name.clone()
            };
            let exit = if call.name == "shell" {
                exit_code_of(&result.content)
            } else {
                None
            };
            let signature = error_signature(&what_failed(said));
            kind.map(|k| fingerprint(k, &program, exit, &signature))
        } else if no_effect {
            kind.map(|k| no_effect_fingerprint(k, &description))
        } else {
            None
        };
        let succeeded = observed.is_none();
        // A job that started says nothing yet about how its command goes, so it neither
        // confirms nor contradicts what memory predicts of the command.
        let job_started = result.ok && starts_job(&call.name, &args);
        let mut checked = Vec::new();
        if !job_started {
            let fixed_since = self.fixed_since(&description);
            checked = self.cross_check(
                &briefing,
                succeeded,
                !no_effect,
                observed.clone(),
                seq,
                fixed_since,
            )?;
            checked.extend(self.settle_consult(&description, succeeded, observed.clone(), seq)?);
        }

        // Whether memory's advice helped, measured from what just happened. This is only
        // counted for actions memory was consulted about, which is what the briefing was.
        if !briefing.is_empty() && !job_started {
            let records = briefing.record_ids();
            let followed = briefing
                .items
                .iter()
                .any(|item| item.exact || advice_matches(&item.record, &description));
            apply_feedback(&mut self.state.feedback, &records, followed, succeeded);
            for id in &records {
                let _ = self.memory.note_feedback(*id, followed, succeeded);
            }
        }

        let failing = self.state.open_failures.first().map(|f| f.key.clone());
        let project = self.project_key();
        let mut ctx = Ctx {
            store: &mut *self.memory,
            run_id: &self.run_id,
            project_id: project.as_deref(),
            game_id: self.state.game_id.as_deref(),
            target_hash: self.state.target_hash.as_deref(),
            step,
            seq,
            switches: self.settings.memory,
        };
        // Memory learns from commands that worked. It is not shown the one a job started,
        // only whether files changed.
        let no_command = Value::Null;
        let events = self.state.capture.on_action(
            &mut ctx,
            &call.name,
            if job_started { &no_command } else { &args },
            &description,
            result.ok && !no_effect,
            said,
            (before.as_deref(), after.as_deref()),
            failing.as_deref(),
        )?;
        self.memory_events(events)?;

        let mut failure_record = None;
        if let Some(fp) = observed.clone() {
            let text = if no_effect && kind == Some(ActionKind::Desktop) {
                format!("{description} ran but the window looked the same afterwards")
            } else if no_effect {
                format!("{description} ran but left the file unchanged")
            } else {
                what_failed(said).into_owned()
            };
            if own_slip(&text) {
                // A slip in how the tool was called teaches nothing about the project, so
                // memory keeps none, but the stuck detector still counts it.
                self.state.stuck.note_failure(step, criterion, fp.as_str());
            } else {
                failure_record = Some(self.record_failure(
                    &description,
                    criterion,
                    fp,
                    &text,
                    seq,
                    &checked,
                    false,
                )?);
            }
        } else if kind.is_some() {
            self.resolve_failure(&description, seq)?;
        }

        // What this action did, in the ledger that stops loops. A refusal is a failure
        // too: an action that keeps being refused must not be retried forever either.
        let verdict = if failed || refused {
            AttemptVerdict::Failed
        } else if no_effect {
            AttemptVerdict::NoEffect
        } else {
            AttemptVerdict::Worked
        };
        self.state.ledger.note(
            &key,
            &description,
            criterion,
            step,
            verdict,
            observed.as_ref().map(Fingerprint::as_str),
            failure_record.map(|id| id.0),
            (!succeeded).then_some(said),
        );
        if let Some(probe) = &visual_probe {
            self.state.stuck.visual.note(step, probe, result.ok, said);
        }
        if changed && !failed && !job_started {
            for open in &mut self.state.open_failures {
                if open.key != description {
                    open.attempts.push(TriedAction {
                        key: key.clone(),
                        description: description.clone(),
                    });
                    let extra = open.attempts.len().saturating_sub(10);
                    open.attempts.drain(..extra);
                }
            }
        }
        self.remember(step, key, description, succeeded);
        Ok(())
    }

    /// The action about to run and the ones that worked in recent steps, for
    /// `memory_glue::without_echoes`.
    fn done_actions(&self, current: &str) -> Vec<String> {
        std::iter::once(current.to_string())
            .chain(
                self.state
                    .recent
                    .iter()
                    .filter(|a| a.ok)
                    .map(|a| a.description.clone()),
            )
            .collect()
    }

    fn remember(&mut self, step: u32, key: String, description: String, ok: bool) {
        self.state.recent.push_back(RecentAction {
            step,
            key,
            description,
            ok,
        });
        while self.state.recent.len() > RECENT_ACTIONS {
            self.state.recent.pop_front();
        }
    }

    /// Writes a failure to memory in the step that saw it, links what was tried since the
    /// same action last failed, and feeds the stuck detector.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_failure(
        &mut self,
        key: &str,
        criterion: u32,
        fp: Fingerprint,
        error: &str,
        seq: u64,
        checked: &[RecordId],
        baseline: bool,
    ) -> Result<RecordId, SupervisorError> {
        let step = self.steps;
        let signature = error_signature(error);
        let capture = FailureCapture {
            scope: self.scope.clone(),
            platform: self.platform,
            fingerprint: fp.clone(),
            context: key.to_string(),
            error: tail(error, 2_000),
            note: format!("`{key}` failed: {}", flatten(&signature, 200)),
            evidence: self.run_evidence(seq),
        };
        let captured = capture_failure(&mut *self.memory, capture, checked)?;
        let id = captured.id();
        if let Some(game_id) = self.state.game_id.clone() {
            let _ =
                self.memory
                    .link_record_game(id, Some(&game_id), self.state.target_hash.as_deref());
        }
        self.event(
            EventKind::Memory,
            json!({
                "step": step,
                "action": match captured {
                    _ if baseline => "check_not_passing_yet",
                    Captured::New(_) => "failure_recorded",
                    Captured::Repeat(_) => "failure_repeated",
                },
                "record": id.0,
                "fingerprint": fp.as_str(),
                "context": key,
            }),
        )?;

        let evidence = self.run_evidence(seq);
        let mut linked = None;
        match self.state.open_failures.iter_mut().find(|f| f.key == key) {
            Some(open) => {
                // The same failure again after changes: those changes did not fix it. A
                // different failure means the changes did something, so they are not
                // marked as failed, and the new failure takes over.
                if open.fingerprint == fp.as_str() && !open.attempts.is_empty() {
                    let tried: Vec<Attempt> = open.attempts.iter().map(to_attempt).collect();
                    self.memory.link_outcome(
                        RecordId(open.record),
                        format_attempts(&tried),
                        FixOutcome::Failed,
                        evidence,
                    )?;
                    linked = Some((open.record, tried.len()));
                }
                open.attempts.clear();
                open.record = id.0;
                open.fingerprint = fp.as_str().to_string();
                open.seq = seq;
            }
            None => {
                self.state.open_failures.push(OpenFailure {
                    key: key.to_string(),
                    record: id.0,
                    fingerprint: fp.as_str().to_string(),
                    seq,
                    attempts: Vec::new(),
                });
                let extra = self
                    .state
                    .open_failures
                    .len()
                    .saturating_sub(MAX_OPEN_FAILURES);
                self.state.open_failures.drain(..extra);
            }
        }
        if let Some((record, count)) = linked {
            self.event(
                EventKind::Memory,
                json!({"step": step, "action": "attempts_failed", "record": record, "attempts": count}),
            )?;
        }
        self.state.stuck.note_failure(step, criterion, fp.as_str());

        // Anything memory already knows about this exact failure, such as a lesson from
        // an earlier run, is worth showing now. The record just written is not.
        self.state.shown.push((id.0, step));
        let action = ActionDescriptor {
            kind: ActionKind::Verifier,
            summary: key.to_string(),
            fingerprint: Some(fp),
            scope: self.scope.clone(),
            platform: self.platform,
            repeated: false,
        };
        let mut briefing = self.memory.before_action(&action)?;
        briefing.items.retain(|item| item.exact);
        self.show_briefing(
            &briefing,
            &format!(
                "Memory has seen this failure of `{}` before:",
                flatten(key, HEADING_CHARS)
            ),
        )?;
        Ok(id)
    }

    /// An action that had failed now worked. If anything changed in between, the changes
    /// are linked to the failure as what worked and a lesson is written.
    pub(super) fn resolve_failure(&mut self, key: &str, seq: u64) -> Result<(), SupervisorError> {
        let Some(pos) = self.state.open_failures.iter().position(|f| f.key == key) else {
            return Ok(());
        };
        let open = self.state.open_failures.remove(pos);
        let failure_id = RecordId(open.record);
        if open.attempts.is_empty() {
            // Nothing the runtime saw changed in between, so there is no fix to learn.
            // The failure may be flaky or depend on something outside the working folder.
            self.event(
                EventKind::Memory,
                json!({"step": self.steps, "action": "failure_cleared", "record": failure_id.0, "context": key}),
            )?;
            return Ok(());
        }
        let worked: Vec<Attempt> = open.attempts.iter().map(to_attempt).collect();
        self.memory.link_outcome(
            failure_id,
            format_attempts(&worked),
            FixOutcome::Worked,
            self.run_evidence(seq),
        )?;
        let failure = self.memory.get(failure_id)?;
        let criterion = match key
            .strip_prefix("verify #")
            .and_then(|rest| rest.split(':').next())
            .and_then(|n| n.parse().ok())
        {
            Some(n) => n,
            None => self.current_criterion()?,
        };
        let signature = failure
            .body
            .error
            .as_ref()
            .map(|e| flatten(&error_signature(e.as_str()), 120))
            .unwrap_or_default();
        let what = if signature.is_empty() {
            format!("`{key}` fails")
        } else {
            format!("`{key}` fails with {signature}")
        };
        let descriptions: Vec<String> = worked.iter().map(|a| a.description.clone()).collect();
        self.state
            .capture
            .on_fixed(self.steps, seq, criterion, &what, &descriptions);
        let evidence = self.run_evidence(seq);
        let lesson = write_lesson(&mut *self.memory, &failure, &worked, evidence)?;
        if let Some(game_id) = self.state.game_id.clone() {
            let _ = self.memory.link_record_game(
                lesson,
                Some(&game_id),
                self.state.target_hash.as_deref(),
            );
        }
        self.event(
            EventKind::Memory,
            json!({"step": self.steps, "action": "lesson_recorded", "record": lesson.0, "failure": failure_id.0}),
        )?;
        Ok(())
    }
}
