//! Checking finish claims: running the checks, visual checks, and the finish audit.

use super::*;

impl<'a> Supervisor<'a> {
    /// Handles `finish`. Returns the claim to check once the rest of the reply has run.
    pub(super) fn take_claim(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<Option<(u64, String)>, SupervisorError> {
        self.log_call(step, call)?;
        if let Some(open) = self.uncollected() {
            let content = format!("not checked: {open}");
            self.answer(step, call, false, &content, json!({}))?;
            return Ok(None);
        }
        let result = self.tools.call(self.ctx, "finish", &call.arguments);
        let Some(summary) = result.finish_summary else {
            self.answer(step, call, false, &result.content, json!({}))?;
            return Ok(None);
        };
        let content = if !self.contract.criteria.is_empty() {
            "claim received. The runtime is running the checks now.".to_string()
        } else if self.audited() {
            "claim received. The runtime is matching it to the run's results now.".to_string()
        } else {
            format!("finished: {summary}")
        };
        let seq = self.answer(step, call, true, &content, json!({"claim": true}))?;
        let claim_id = self.tasks.record_claim(&self.run_id, step, seq, &summary)?;
        Ok(Some((claim_id, summary)))
    }

    /// Settles a `finish` claim. Every check runs again, and once they all pass the finish
    /// audit decides. With neither checks nor an audit it is accepted as is.
    pub(super) fn check_claim(
        &mut self,
        claim_id: u64,
        summary: String,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let (changed_at, round) = self.before_checks();
        if self.contract.criteria.is_empty() {
            return self.settle_by_audit(claim_id, summary, changed_at, round);
        }
        let (all, report) = self.verify("claim", true)?;
        if all {
            return self.settle_by_audit(claim_id, summary, changed_at, round);
        }
        // Only checks that passed before the work are in the way. The executor is asked to
        // change them, and if it does not, its planner decides: the work is not verified.
        if self.only_unproven {
            if self.state.audit_rejections >= AUDIT_REJECTIONS {
                self.tasks.settle_claim(claim_id, "needs_review")?;
                return Ok(Some(Outcome::NeedsReview {
                    report: format!("{summary}\n\nNot verified:\n{report}"),
                }));
            }
            self.state.audit_rejections += 1;
        }
        self.tasks.settle_claim(claim_id, "rejected")?;
        self.pending_notes.push(format!(
            "You called finish, but not every check passes, so the run goes on.\n{report}"
        ));
        Ok(None)
    }

    pub(super) fn verify_tool(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<Option<Outcome>, SupervisorError> {
        self.log_call(step, call)?;
        let (changed_at, round) = self.before_checks();
        let (all, report) = self.verify("tool", true)?;
        self.answer(step, call, true, &report, json!({}))?;
        if !all {
            return Ok(None);
        }
        self.end_if_proven(
            "verify",
            "Every check passed when the model ran verify.",
            changed_at,
            round,
        )
    }

    /// Whether this run's end is held to the requirement ledger. An executor's is not: it
    /// does one piece of the goal, and its planner looks at the work.
    pub(super) fn audited(&self) -> bool {
        self.settings.executor_of.is_none()
    }

    /// When the files last changed and where the log stands, taken before the checks run,
    /// since a check may write files of its own.
    pub(super) fn before_checks(&self) -> (u64, u64) {
        let changed_at = if self.audited() {
            newest_change(&self.ctx.workdir, self.settings.run_dir.as_deref())
        } else {
            0
        };
        (changed_at, self.log.len())
    }

    /// Settles a claim whose checks, if there are any, all passed. This is the only way a
    /// claim ends a run.
    pub(super) fn settle_by_audit(
        &mut self,
        claim_id: u64,
        summary: String,
        changed_at: u64,
        round: u64,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let has_checks = !self.contract.criteria.is_empty();
        if !self.audited() {
            self.tasks.settle_claim(claim_id, "accepted")?;
            return Ok(Some(if has_checks {
                Outcome::Verified { summary }
            } else {
                Outcome::Finished { summary }
            }));
        }
        let why = match self.audit_finish("claim", Some(&summary), changed_at, round)? {
            // The claim stays open, so a resume settles it.
            Gate::Stopped => return Ok(Some(Self::stopped())),
            Gate::Proven => {
                self.tasks.settle_claim(claim_id, "accepted")?;
                return Ok(Some(Outcome::Verified { summary }));
            }
            Gate::Unmet(why) if self.state.audit_rejections < AUDIT_REJECTIONS => {
                self.state.audit_rejections += 1;
                self.tasks.settle_claim(claim_id, "rejected")?;
                self.pending_notes.push(format!(
                    "You called finish, but the run's results do not show all of what the goal asks for, so the run goes on.\n{why}\n\n{SHOW_IT}"
                ));
                return Ok(None);
            }
            Gate::Unmet(why) | Gate::Review(why) => why,
        };
        self.tasks.settle_claim(claim_id, "needs_review")?;
        Ok(Some(Outcome::NeedsReview {
            report: format!("{summary}\n\nNot proven, so this needs your review:\n{why}"),
        }))
    }

    /// Ends the run, without a claim, when every check passed and the audit finds the rest
    /// of the goal shown too. Otherwise the model is told what is not and goes on.
    pub(super) fn end_if_proven(
        &mut self,
        trigger: &str,
        summary: &str,
        changed_at: u64,
        round: u64,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let verified = Outcome::Verified {
            summary: summary.to_string(),
        };
        if !self.audited() {
            return Ok(Some(verified));
        }
        if let Some(open) = self.uncollected() {
            self.pending_notes
                .push(format!("Every check passes, but the run goes on: {open}"));
            return Ok(None);
        }
        let waits = self
            .contract
            .requirements
            .iter()
            .any(|r| r.proof == Proof::UserConfirmation);
        if waits || self.state.early_audits >= EARLY_AUDITS {
            self.pending_notes.push(
                "Every check passes. Call finish once everything the goal asks for is done and shown by a result from after your last file change.".into(),
            );
            return Ok(None);
        }
        self.state.early_audits += 1;
        match self.audit_finish(trigger, None, changed_at, round)? {
            Gate::Stopped => Ok(Some(Self::stopped())),
            Gate::Proven => Ok(Some(verified)),
            Gate::Unmet(why) | Gate::Review(why) => {
                self.pending_notes.push(format!(
                    "Every check passes, but the run's results do not show all of what the goal asks for.\n{why}\n\n{SHOW_IT}"
                ));
                Ok(None)
            }
        }
    }

    /// Matches every requirement to a result of the run, in a fresh context, and records
    /// where each stands. Every audit judges all of them again.
    fn audit_finish(
        &mut self,
        trigger: &str,
        claim: Option<&str>,
        changed_at: u64,
        round: u64,
    ) -> Result<Gate, SupervisorError> {
        let requirements = self.contract.requirements.clone();
        let mut catalog = Catalog::new(changed_at, round);
        // A background executor worked on a copy made when it was handed out. What it
        // showed counts by that time, not by when it was logged here.
        let stale: Vec<u32> = self
            .state
            .jobs
            .iter()
            .filter(|job| job.started_ms < changed_at)
            .flat_map(|job| job.executors.iter().map(|e| e.number))
            .collect();
        self.log.scan_from(0, &mut |mut event| {
            let from = event.data["executor"].as_u64();
            if event.kind != EventKind::Executor
                || !from.is_some_and(|n| stale.contains(&(n as u32)))
            {
                // A recording of another machine than the one the overlay is drawn on
                // is no timed tracking evidence, whatever its log line says.
                if event.kind == EventKind::ToolResult {
                    crate::desktop::drop_off_machine_timing(&mut event.data);
                } else if event.kind == EventKind::Executor
                    && event.data["kind"] == json!(EventKind::ToolResult)
                {
                    crate::desktop::drop_off_machine_timing(&mut event.data["data"]);
                }
                catalog.note(event);
            }
            true
        })?;
        let window = self
            .settings
            .context_window
            .unwrap_or_else(|| self.model.capabilities().context_window as usize);
        // Half the window, at four characters a token.
        catalog.trim(window.saturating_mul(2).min(AUDIT_CHARS));

        let mut data = json!({"step": self.steps, "action": "audit", "trigger": trigger});
        let mut problem = None;
        let provable = requirements
            .iter()
            .any(|r| r.proof != Proof::UserConfirmation);
        let nothing_to_show = catalog.is_empty();
        let audit = if !provable || nothing_to_show {
            finish_audit::all_open(
                &requirements,
                "the run has no result from after the last file change that could show it",
            )
        } else {
            let Some((reply, usage)) = self.ask_audit(claim, &requirements, &catalog)? else {
                return Ok(Gate::Stopped);
            };
            data["replied"] = json!(reply.is_ok());
            data["usage"] = usage;
            reply
                .and_then(|text| finish_audit::judge(&text, &requirements, &catalog))
                .unwrap_or_else(|error| {
                    data["error"] = json!(error);
                    problem = Some(format!("The finish audit did not work: {error}"));
                    finish_audit::all_open(&requirements, "the finish audit did not work")
                })
        };
        data["items"] = audit
            .findings
            .iter()
            .map(|f| {
                json!({
                    "id": f.id,
                    "status": f.status.as_str(),
                    "note": f.note,
                    "evidence_event": f.event,
                })
            })
            .collect();
        data["missing"] = json!(audit.missing);
        data["totals"] = json!(self.state.tokens);
        self.event(EventKind::Requirements, data)?;
        for f in &audit.findings {
            self.tasks
                .set_requirement(&self.run_id, f.id, f.status, Some(&f.note), f.event)?;
        }
        self.state.audit_missing = audit.missing.clone();

        if let Some(problem) = problem {
            return Ok(Gate::Review(problem));
        }
        let Audit { findings, missing } = audit;
        let mut lines = Vec::new();
        let mut unmet = !missing.is_empty();
        for (finding, requirement) in findings.iter().zip(&requirements) {
            if finding.status == RequirementStatus::Open {
                unmet |= finding.note != NEEDS_PERSON;
                lines.push(format!("- {}: {}", requirement.text, finding.note));
            }
        }
        lines.extend(
            missing
                .iter()
                .map(|m| format!("- {m}: asked for, and nothing shows it")),
        );
        let has_checks = !self.contract.criteria.is_empty();
        if !has_checks {
            lines.push("- The goal has no automatic checks.".into());
        }
        let why = lines.join("\n");
        Ok(if unmet && !nothing_to_show {
            Gate::Unmet(why)
        } else if lines.is_empty() && !requirements.is_empty() {
            Gate::Proven
        } else {
            Gate::Review(why)
        })
    }

    /// The audit's one model call: the run's own model, with no tools and none of the
    /// conversation. Gives the reply or why there is none, with the usage to log, or None
    /// when the person stopped the run meanwhile.
    #[allow(clippy::type_complexity)]
    fn ask_audit(
        &mut self,
        claim: Option<&str>,
        requirements: &[Requirement],
        catalog: &Catalog,
    ) -> Result<Option<(Result<String, String>, Value)>, SupervisorError> {
        let mut message = Message::user(finish_audit::prompt(
            &self.contract.goal,
            &self.state.person_messages,
            requirements,
            claim,
            catalog,
        ));
        if self.model.capabilities().images
            && !self.text_only
            && requirements.iter().any(|r| r.proof.shown_in_pictures())
        {
            for (label, file) in catalog.pictures(AUDIT_PICTURES) {
                if let Ok(bytes) = std::fs::read(&file) {
                    message
                        .content
                        .push(ContentPart::Text(format!("The picture of [{label}]:")));
                    message
                        .content
                        .push(ContentPart::ImageUrl(png_data_url(&bytes)));
                }
            }
        }
        let mut messages = vec![message];
        if let Some(limit) = self.image_limit {
            fit_images(&mut messages, limit);
        }
        let request = ModelRequest {
            messages,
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
        self.model.require_tool_calls(false);
        // Streamed, so a slow reply is not cut off as a quiet connection, but not shown:
        // it is not a step of the run.
        let mut draft = Draft::new(None, self.steps);
        let reply = complete_with_retry(
            &mut *self.model,
            &request,
            &mut *self.log,
            self.steps,
            self.session_start,
            budget,
            &stop,
            Some(&mut draft),
        )?;
        let response = match reply {
            Ok(response) => response,
            Err(_) if self.stop_requested() => return Ok(None),
            Err(error) => return Ok(Some((Err(error.to_string()), Value::Null))),
        };
        let cost = response
            .usage
            .and_then(|u| u.cost_at(self.model.capabilities().price));
        let usage = response.usage.map_or(Value::Null, |u| {
            self.state
                .tokens
                .add(u.prompt_tokens, u.completion_tokens, u.cached_tokens);
            self.state.tokens.add_cost(cost);
            json!({
                "prompt_tokens": u.prompt_tokens,
                "completion_tokens": u.completion_tokens,
                "cached_tokens": u.cached_tokens,
                "cost_micros": cost,
            })
        });
        Ok(Some((Ok(response.message.text()), usage)))
    }

    /// Runs the checks. Checks that already passed are skipped unless `include_verified`
    /// is set. Returns whether every check now passes and a report for the model.
    ///
    /// The run before the first step (`trigger` "start") is the baseline: a check is meant
    /// to fail then, since the work is what makes it pass, so that failure is reported as
    /// not passing yet, not as a failure. It is still kept, so memory learns what made the
    /// check pass and which attempts did not.
    pub(super) fn verify(
        &mut self,
        trigger: &str,
        include_verified: bool,
    ) -> Result<(bool, String), SupervisorError> {
        let step = self.steps;
        let timeout = Duration::from_secs(self.settings.verify_timeout_secs);
        let mut lines = Vec::new();
        let mut all = true;
        let baseline = trigger == "start";
        let (mut failed, mut unproven) = (false, false);
        for task in self.tasks.tasks(&self.run_id)? {
            if task.status == TaskStatus::Verified && !include_verified {
                lines.push(format!("#{} {}: passed earlier", task.id, task.description));
                continue;
            }
            let key = check_key(task.id, &task.verifier);
            let visual = matches!(task.verifier, Verifier::Visual { .. });
            let (verdict, visual_detail) = if visual {
                self.run_visual(&task.verifier)
            } else {
                let verdict = self
                    .run_check(&task.verifier, timeout)
                    .unwrap_or_else(|e| Verdict {
                        passed: false,
                        exit_code: None,
                        timed_out: false,
                        output: e.to_string(),
                        elapsed: Duration::ZERO,
                    });
                (verdict, Value::Null)
            };
            let output = redact(&verdict.output).as_str().to_string();
            let mut data = json!({
                "step": step,
                "task": task.id,
                "trigger": trigger,
                "check": task.verifier.describe(),
                "passed": verdict.passed,
                "exit_code": verdict.exit_code,
                "timed_out": verdict.timed_out,
                "elapsed_ms": verdict.elapsed.as_millis() as u64,
                "output": tail(&output, CHECK_OUTPUT_LOGGED),
            });
            if self.check_reused.take() {
                data["reused"] = json!(true);
            }
            if visual {
                data["visual"] = visual_detail;
            }
            // An executor's check that passed before the work says nothing about it.
            if baseline && verdict.passed && !self.audited() {
                self.state.passed_at_start.push(task.id);
            }
            let already = verdict.passed && self.state.passed_at_start.contains(&task.id);
            if already {
                data["already_passing"] = json!(true);
            }
            let seq = self.event(EventKind::Verification, data)?;
            if already {
                all = false;
                unproven = true;
                lines.push(format!(
                    "#{} {}: passes, but it passed before any work was done, so it does not show the work. Change it with {UPDATE_CHECK_TOOL} to one that does",
                    task.id, task.description
                ));
                continue;
            }
            let observed = (!verdict.passed).then(|| match &task.verifier {
                // A visual verdict's wording changes from run to run, so its fingerprint
                // is the check itself: the same check failing again is the same failure.
                Verifier::Visual { .. } => fingerprint(
                    ActionKind::Verifier,
                    "visual",
                    None,
                    &task.verifier.describe(),
                ),
                Verifier::Command { command, .. } => fingerprint(
                    ActionKind::Verifier,
                    &program_of(command),
                    verdict.exit_code,
                    &error_signature(&output),
                ),
                Verifier::Manual => fingerprint(ActionKind::Verifier, "manual", None, ""),
            });
            let checked = self.settle_consult(&key, verdict.passed, observed.clone(), seq)?;
            match observed {
                None => {
                    let was_open = task.status == TaskStatus::Open;
                    if was_open {
                        self.state.last_progress = self.steps;
                        self.tasks.set_task_status(
                            &self.run_id,
                            task.id,
                            TaskStatus::Verified,
                            Some(seq),
                        )?;
                    }
                    self.resolve_failure(&key, seq)?;
                    if was_open || include_verified {
                        self.state.capture.on_check_passed(
                            step,
                            seq,
                            task.id,
                            &task.description,
                            &self.state.ledger,
                        );
                    }
                    if was_open {
                        self.criterion_verified(task.id, seq)?;
                    }
                    lines.push(format!("#{} {}: passed", task.id, task.description));
                }
                Some(fp) => {
                    all = false;
                    failed = true;
                    self.state.capture.on_check_failed(step, task.id);
                    if task.status == TaskStatus::Verified {
                        self.tasks.set_task_status(
                            &self.run_id,
                            task.id,
                            TaskStatus::Open,
                            None,
                        )?;
                    }
                    self.tasks.note_failed_check(
                        &self.run_id,
                        task.id,
                        &tail(&output, CHECK_OUTPUT_LOGGED),
                    )?;
                    let how = if visual {
                        "visual check".to_string()
                    } else if verdict.timed_out {
                        "timed out".to_string()
                    } else {
                        verdict
                            .exit_code
                            .map_or("did not run".to_string(), |c| format!("exit code {c}"))
                    };
                    let id =
                        self.record_failure(&key, task.id, fp, &output, seq, &checked, baseline)?;
                    if baseline {
                        lines.push(format!(
                            "#{} {}: not passing yet ({how}), expected before the work\n{}",
                            task.id,
                            task.description,
                            tail(&output, CHECK_OUTPUT_SHOWN)
                        ));
                        continue;
                    }
                    lines.push(format!(
                        "#{} {}: FAILED ({how}, memory {id})\n{}",
                        task.id,
                        task.description,
                        tail(&output, CHECK_OUTPUT_SHOWN)
                    ));
                }
            }
        }
        self.only_unproven = unproven && !failed;
        self.criterion_changed()?;
        Ok((all, lines.join("\n")))
    }

    /// Runs a visual check: gets the frame, loads the reference, and asks the judge.
    /// Problems such as a missing file or no screen access fail the check with a reason.
    /// Runs a command check once it is this run's turn. Executors working side by side
    /// share one turn, so their builds and test runs do not all go at once.
    pub(super) fn run_check(
        &self,
        verifier: &Verifier,
        timeout: Duration,
    ) -> Result<Verdict, makingrest_goal::VerifyError> {
        self.run_check_in(self.ctx, verifier, timeout)
    }

    /// [`run_check`](Self::run_check) in the folder of `ctx`, which is another one for an
    /// executor that will work in its own copy.
    pub(super) fn run_check_in(
        &self,
        ctx: &ToolContext,
        verifier: &Verifier,
        timeout: Duration,
    ) -> Result<Verdict, makingrest_goal::VerifyError> {
        // A check runs without the shell tool, so what that refuses is refused here: no
        // check may change goals.db or any other of MakingRest's own data.
        if let Verifier::Command { command, .. } = verifier
            && let Err(why) = ctx.check_command(command)
        {
            return Ok(Verdict {
                passed: false,
                exit_code: None,
                timed_out: false,
                output: format!("the check was not run: {why}"),
                elapsed: Duration::ZERO,
            });
        }
        let _turn = self.settings.run_dir.as_ref().map(|dir| {
            let planner = self.settings.executor_of.as_ref().map(|e| e.run.as_str());
            // Waiting longer than one check may take means something is wrong with the
            // other run, and this one goes ahead.
            crate::checkturn::take(
                &crate::checkturn::lock_path(dir, planner),
                timeout + Duration::from_secs(30),
            )
        });
        // The same check on the same, unchanged folder gives the same verdict: reuse it
        // rather than run a build or a test suite again. See checkmemo. Workbench numeric
        // verification is dynamic (it polls the screen), so it is never memoized.
        let dynamic = self.settings.workbench.is_some()
            && matches!(
                verifier,
                Verifier::Command { command, .. }
                    if command.contains("makingrest-wb verify")
                        || (command.contains("MAKINGREST_WB") && command.contains("verify"))
            );
        if dynamic {
            return run_verifier(verifier, &ctx.workdir, timeout);
        }
        let key = match verifier {
            Verifier::Command { .. } => Some(verifier.describe()),
            _ => None,
        };
        let Some(key) = key else {
            return run_verifier(verifier, &ctx.workdir, timeout);
        };
        let tree = crate::checkmemo::fingerprint(&ctx.workdir);
        if let Some(verdict) = crate::checkmemo::reuse(&ctx.workdir, &key, &tree) {
            self.check_reused.set(true);
            return Ok(verdict);
        }
        let generation = crate::checkmemo::generation();
        let result = run_verifier(verifier, &ctx.workdir, timeout);
        if let Ok(verdict) = &result {
            crate::checkmemo::keep(&ctx.workdir, &key, tree, generation, verdict);
        }
        result
    }

    fn run_visual(&mut self, verifier: &Verifier) -> (Verdict, Value) {
        let start = Instant::now();
        let result = self.visual_outcome(verifier);
        let (passed, output, detail) = match result {
            Ok((outcome, detail)) => (outcome.passed, outcome.summary, detail),
            Err(reason) => (false, format!("failed: {reason}"), json!({"error": reason})),
        };
        (
            Verdict {
                passed,
                exit_code: None,
                timed_out: false,
                output,
                elapsed: start.elapsed(),
            },
            detail,
        )
    }

    fn visual_outcome(
        &mut self,
        verifier: &Verifier,
    ) -> Result<(makingrest_perception::VisualOutcome, Value), String> {
        let Verifier::Visual {
            description,
            reference_image,
            window,
            image,
            threshold,
            judge,
            pixel_compare,
        } = verifier
        else {
            return Err("not a visual check".into());
        };
        let workdir = self.ctx.workdir.clone();
        let load = |path: &str| -> Result<Frame, String> {
            let resolved = resolve_in_workdir(&workdir, path)?;
            Frame::load(&resolved).map_err(|e| e.to_string())
        };
        // Goal images are kept in the run's folder, outside the working directory.
        let load_reference = |path: &str| -> Result<Frame, String> {
            let candidate = Path::new(path);
            if candidate.is_absolute()
                && let Some(run_dir) = &self.settings.run_dir
                && candidate.starts_with(run_dir)
                && !path.contains("..")
            {
                return Frame::load(candidate).map_err(|e| e.to_string());
            }
            load(path)
        };
        let (frame, source) = match image {
            Some(path) => (load(path)?, path.clone()),
            None => {
                let Some(desktop) = self.desktop.as_deref_mut() else {
                    return Err("this check looks at the screen, and the run has no desktop access. Start it with --window <title> or --full-screen".into());
                };
                let (frame, saved, label) = desktop.capture_for_check(window.as_deref())?;
                self.step_screen = desktop.last_hash().map(str::to_string);
                (frame, format!("{label}, saved as {}", saved.display()))
            }
        };
        let reference = match reference_image {
            Some(path) => Some(load_reference(path)?),
            None => None,
        };
        let check = VisualCheck {
            description,
            reference: reference.as_ref(),
            threshold: threshold.unwrap_or(DEFAULT_THRESHOLD),
            use_judge: judge.unwrap_or(reference.is_none()),
            pixel_compare: pixel_compare.unwrap_or(true),
        };
        let outcome = run_visual_check(&frame, &check, self.judge.as_deref_mut())
            .map_err(|e| e.to_string())?;
        let detail = json!({
            "source": source,
            "screen_hash": frame.screen_hash(),
            "diff": outcome.diff,
            "judge": outcome.judge.as_ref().map(|v| json!({"pass": v.passed, "reason": v.reason})),
        });
        Ok((outcome, detail))
    }
}
