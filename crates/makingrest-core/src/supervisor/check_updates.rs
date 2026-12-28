//! Changing a check that is written wrong or stale, and seeing what is wrong with one.

use super::*;

impl<'a> Supervisor<'a> {
    /// What is wrong with how a check is written, seen without running it.
    fn written_wrong(&self, verifier: &Verifier) -> Option<String> {
        let Verifier::Command { command, .. } = verifier else {
            return None;
        };
        delegate::check_pitfall(command)
            .or_else(|| self.ctx.check_command(command).err())
            .or_else(|| {
                makingrest_goal::syntax_problem(verifier)
                    .map(|why| format!("the shell cannot read it: {}", tail(&why, 400)))
            })
    }

    /// The first of a handoff's checks that is written wrong, and why.
    pub(super) fn checks_written_wrong(&self, checks: &[String]) -> Option<String> {
        checks.iter().find_map(|command| {
            let why = self.written_wrong(&exits_well(command))?;
            Some(format!(
                "the check `{command}` cannot pass as written, because {why}. Fix the check."
            ))
        })
    }

    /// Runs a handoff's checks before the work, in the folder its executor will work in,
    /// and says what is wrong with them.
    ///
    /// A check that cannot pass whatever the executor does (a program or module that is not
    /// installed, a syntax error in its own code) would only burn the executor's steps. One
    /// that passes already shows nothing, however often it passes afterwards, so it has to
    /// be changed: the same check is refused again.
    pub(super) fn baseline_problem(
        &self,
        checks: &[String],
        ctx: &ToolContext,
        place: &str,
    ) -> Option<String> {
        let timeout = Duration::from_secs(self.settings.verify_timeout_secs.clamp(1, 60));
        let mut passing = Vec::new();
        for command in checks {
            let verdict = self.run_check_in(ctx, &exits_well(command), timeout);
            // This verdict is not logged, so neither is that it was reused.
            self.check_reused.set(false);
            let Ok(verdict) = verdict else {
                continue;
            };
            if verdict.passed {
                passing.push(format!("`{command}`"));
                continue;
            }
            let output = redact(&verdict.output).as_str().to_string();
            if let Some(why) = delegate::broken_check(command, &output) {
                return Some(format!(
                    "the check `{command}` cannot pass as written, because {why}. It ran in {place} and printed:\n```\n{}\n```\nWrite a check that works there (how the project runs its tests; delegate a short task to find out if you do not know).",
                    tail(&output, 800)
                ));
            }
        }
        (!passing.is_empty()).then(|| {
            format!(
                "before any work, {} already passes in {place}. A check that passes now cannot show that the work was done, so it has to be changed. Write one that fails now and passes only once the work is done (for example a test of the new behaviour, or a search for the new code), or leave it out. To also guard something that works today, put both in one check.",
                passing.join(" and ")
            )
        })
    }

    /// Handles `update_check`: changes a check that is written wrong or that no longer
    /// tests the work. The change is logged with its reason before it is made, what the
    /// check was stays in the run's history, and the new one is open until it passes.
    pub(super) fn update_check_tool(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let (mut update, verdict) = match self.read_check_update(step, &args) {
            Ok(read) => read,
            Err(message) => {
                let content = format!("the check was not changed: {message}");
                return self
                    .answer(step, call, false, &content, json!({}))
                    .map(|_| ());
            }
        };
        let mut data =
            serde_json::to_value(&update).map_err(|e| SupervisorError::Setup(e.to_string()))?;
        data["problem"] = args["problem"].clone();
        data["passes_now"] = json!(verdict.passed);
        update.event_seq = self.event(EventKind::CheckUpdated, data)?;
        update.at_ms = UNIX_EPOCH
            .elapsed()
            .map_or(0, |since| since.as_millis() as u64);
        self.tasks.update_check(&self.run_id, &update)?;
        if let Some(criterion) = self
            .contract
            .criteria
            .iter_mut()
            .find(|c| c.id == update.task)
        {
            criterion.replace(update.new.clone());
        }
        self.state.passed_at_start.retain(|id| *id != update.task);
        // How the old check failed is no longer something to fix.
        let old_key = check_key(update.task, &update.old);
        self.state.open_failures.retain(|f| f.key != old_key);
        self.save()?;
        let now = if verdict.passed {
            "It passes as things stand.".to_string()
        } else {
            format!(
                "It does not pass yet:\n{}",
                tail(redact(&verdict.output).as_str(), CHECK_OUTPUT_SHOWN)
            )
        };
        self.answer(
            step,
            call,
            true,
            &format!(
                "Check #{} is now {}. {now}\nThe change and your reason are in the run's history. The runtime runs the check again before the run can end.",
                update.task,
                update.new.describe()
            ),
            json!({"check": update.task}),
        )?;
        Ok(())
    }

    /// Reads an `update_check` call and tries the new check. An error says why the check
    /// stays as it is.
    fn read_check_update(&self, step: u32, args: &Value) -> Result<(CheckUpdate, Verdict), String> {
        let criteria = &self.contract.criteria;
        let number = match &args["check"] {
            Value::String(text) => text.trim().trim_start_matches('#').parse().ok(),
            other => other.as_u64(),
        };
        let Some(criterion) = criteria.iter().find(|c| Some(c.id as u64) == number) else {
            let have: Vec<String> = criteria
                .iter()
                .map(|c| format!("#{} {}", c.id, c.verifier.describe()))
                .collect();
            return Err(format!(
                "`check` must be the number of one of the run's checks: {}",
                have.join("; ")
            ));
        };
        if !matches!(str_arg(args, "problem"), "malformed" | "stale") {
            return Err("`problem` must be `malformed` or `stale`. A check that fails because the work is not done stays".into());
        }
        let reason = str_arg(args, "reason").trim();
        if reason.is_empty() {
            return Err("give `reason`: what is wrong with the check as it is, and why the new one shows the same thing".into());
        }
        let Verifier::Command { expect_exit, .. } = &criterion.verifier else {
            return Err("only a check that runs a command can be changed".into());
        };
        let command = delegate::plain_check(str_arg(args, "command").trim());
        if command.is_empty() {
            return Err("give `command`: the new command".into());
        }
        let expect_exit = match &args["expect_exit"] {
            Value::Null => *expect_exit,
            given => given
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or("`expect_exit` must be an exit code")?,
        };
        let new = Verifier::Command {
            command: command.clone(),
            expect_exit,
        };
        if new == criterion.verifier {
            return Err("the new check is the same as the old one".into());
        }
        if let Some(why) = self.written_wrong(&new) {
            return Err(format!("`{command}` cannot pass as written, because {why}"));
        }
        let timeout = Duration::from_secs(self.settings.verify_timeout_secs);
        let verdict = self
            .run_check(&new, timeout)
            .map_err(|e| format!("`{command}` could not be run: {e}"))?;
        self.check_reused.set(false);
        if !verdict.passed
            && let Some(why) = delegate::broken_check(&command, &verdict.output)
        {
            return Err(format!(
                "`{command}` cannot pass as written, because {why}. It printed:\n{}",
                tail(redact(&verdict.output).as_str(), 800)
            ));
        }
        if verdict.passed && !self.audited() && self.state.last_progress == 0 {
            return Err(format!(
                "`{command}` passes already and you have changed nothing yet, so it could not show that the work was done. Write one that fails until it is"
            ));
        }
        Ok((
            CheckUpdate {
                task: criterion.id,
                step,
                old: criterion.verifier.clone(),
                new,
                reason: redact(reason).as_str().to_string(),
                event_seq: 0,
                at_ms: 0,
            },
            verdict,
        ))
    }
}
