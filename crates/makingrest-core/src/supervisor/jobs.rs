//! Background executor jobs: starting, following, collecting, and settling them.

use super::*;

impl<'a> Supervisor<'a> {
    /// Removes the worktrees in `trees`, but not those background jobs still need.
    pub(super) fn clear_trees(&self, top: &Path, trees: &Path) {
        let Ok(entries) = std::fs::read_dir(trees) else {
            return;
        };
        for path in entries.filter_map(Result::ok).map(|e| e.path()) {
            let needed = self.unsettled_jobs().any(|job| {
                job.executors.iter().any(|e| {
                    path.file_name()
                        .is_some_and(|name| name.to_string_lossy() == format!("x{}", e.number))
                })
            });
            if !needed && remove_worktree(top, &path).is_err() {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }

    /// Removes the worktrees of executors whose changes were merged.
    pub(super) fn remove_trees(
        &mut self,
        step: u32,
        numbers: &[u32],
    ) -> Result<(), SupervisorError> {
        let trees: Vec<String> = self
            .state
            .delegations
            .iter()
            .filter(|d| numbers.contains(&d.number))
            .filter_map(|d| d.worktree.clone())
            .filter(|tree| Path::new(tree).exists())
            .collect();
        let Ok((top, _)) = repo_root(&self.ctx.workdir) else {
            return Ok(());
        };
        for tree in trees {
            if let Err(e) = remove_worktree(&top, Path::new(&tree)) {
                self.event(
                    EventKind::Memory,
                    json!({"step": step, "action": "worktree_left", "path": tree, "error": e.to_string()}),
                )?;
            }
        }
        Ok(())
    }

    /// The background jobs whose changes are not in the working tree yet.
    fn unsettled_jobs(&self) -> impl Iterator<Item = &Job> {
        self.state.jobs.iter().filter(|j| j.ended_seq.is_none())
    }

    /// What the executors of unsettled jobs do, and the files each owns.
    pub(super) fn job_areas(&self) -> Vec<(String, Vec<String>)> {
        self.unsettled_jobs()
            .flat_map(|job| &job.executors)
            .filter_map(|e| self.state.delegations.iter().find(|d| d.number == e.number))
            .map(|d| (clip_line(bare_task(&d.task), 80), d.owns.clone()))
            .collect()
    }

    /// Why `asks` cannot go out beside the background jobs: one of them has a file they
    /// need, or there would be too many executors at once.
    pub(super) fn clash_with_jobs(&self, asks: &[delegate::DelegateArgs]) -> Option<String> {
        for job in self.unsettled_jobs() {
            for held in self
                .state
                .delegations
                .iter()
                .filter(|d| job.has(d.number))
                .flat_map(|d| &d.owns)
            {
                let key = parallel::claim_key(held);
                let wanted = asks.iter().flat_map(|a| &a.owns).find(|path| {
                    parallel::claim_key(path)
                        .zip(key.as_deref())
                        .is_some_and(|(a, b)| parallel::claims_overlap(&a, b))
                });
                if let Some(wanted) = wanted {
                    return Some(format!(
                        "not handed out: `{wanted}` belongs to background job {} (`{held}`) until you collect it, and its changes are not in the working tree before that. Collect it first with {COLLECT_TOOL}, or hand out work on other files.",
                        job.id
                    ));
                }
            }
        }
        let busy = self
            .live_jobs
            .iter()
            .flat_map(|j| &j.followers)
            .filter(|f| !f.ended())
            .count();
        (busy > 0 && busy + asks.len() > MAX_PARALLEL).then(|| {
            format!(
                "not handed out: {busy} executors are working in the background and at most {MAX_PARALLEL} work at once. Collect a job first with {COLLECT_TOOL}, or hand out fewer pieces."
            )
        })
    }

    /// Records a batch as a background job and tells the planner how to come back to it.
    pub(super) fn start_job(
        &mut self,
        step: u32,
        call: &ToolCall,
        batch: Batch,
    ) -> Result<(), SupervisorError> {
        let numbers: Vec<u32> = batch.followers.iter().map(|f| f.number).collect();
        let job = Job {
            id: format!("job-{}", numbers[0]),
            step,
            started_ms: batch.started_ms,
            base: batch.base,
            executors: batch
                .followers
                .iter()
                .map(|f| JobExecutor {
                    number: f.number,
                    events: f.events.clone(),
                    error: f.error.clone(),
                })
                .collect(),
            ended_seq: None,
            collected: false,
        };
        let runs = self.runs_of(&job);
        self.event(
            EventKind::Memory,
            json!({"step": step, "action": parallel::JOB_STARTED, "job": job, "delegations": runs}),
        )?;
        let id = job.id.clone();
        self.state.jobs.push(job);
        self.live_jobs.push(LiveJob {
            id: id.clone(),
            followers: batch.followers,
            told: false,
        });
        self.save()?;
        self.step_learned = true;
        let at_work: Vec<String> = runs
            .iter()
            .map(|d| {
                let task = clip_line(bare_task(&d.task), 80);
                format!("executor run {}, {task}", d.number)
            })
            .collect();
        let mut content = format!(
            "{id} is at work in the background: {}. Go on with something else that is useful now. {STATUS_TOOL} shows how it is doing, and {COLLECT_TOOL} gets its report and its changes, waiting for them with `wait: true`. Until then its changes are not in the working tree, and you cannot finish.",
            at_work.join("; ")
        );
        if self.desktop.is_some() {
            content.push_str(" It has no screen: work that needs one goes out with delegate, without `background`.");
        }
        let data = json!({"job": id, "executors": numbers, "background": true});
        self.answer(step, call, true, &content, data)?;
        Ok(())
    }

    fn runs_of(&self, job: &Job) -> Vec<Delegation> {
        let runs = self.state.delegations.iter();
        runs.filter(|d| job.has(d.number)).cloned().collect()
    }

    /// Copies in what the executors of background jobs did since the last look.
    pub(super) fn poll_jobs(&mut self) -> Result<(), SupervisorError> {
        for follower in self.live_jobs.iter_mut().flat_map(|j| &mut j.followers) {
            self.job_news |= follower.poll(&mut *self.log)?;
        }
        Ok(())
    }

    /// Tells the planner, once each, of background jobs that have ended.
    pub(super) fn announce_ended_jobs(&mut self) {
        for job in &mut self.live_jobs {
            if job.ended() && !std::mem::replace(&mut job.told, true) {
                self.pending_notes.push(format!(
                    "Background job {} has ended. Get its report and its changes with {COLLECT_TOOL}.",
                    job.id
                ));
            }
        }
    }

    /// The background job a call names, by its place in the list. A call that names none
    /// means the only one not collected yet.
    fn named_job(&self, args: &Value) -> Result<usize, String> {
        let jobs = &self.state.jobs;
        let list = |all: Vec<&Job>| {
            let ids: Vec<&str> = all.iter().map(|j| j.id.as_str()).collect();
            ids.join(", ")
        };
        let named = match [&args["job"], &args["id"]]
            .into_iter()
            .find(|v| !v.is_null())
        {
            Some(Value::String(text)) => text.trim().to_string(),
            Some(other) => other.to_string(),
            None => {
                let open: Vec<&Job> = jobs.iter().filter(|j| !j.collected).collect();
                return match open.as_slice() {
                    [only] => Ok(jobs.iter().position(|j| j.id == only.id).unwrap_or(0)),
                    [] => Err("no background job is waiting to be collected".into()),
                    _ => Err(format!("name the `job`: one of {}", list(open))),
                };
            }
        };
        jobs.iter()
            .position(|j| j.id == named || j.id == format!("job-{named}"))
            .ok_or_else(|| {
                if jobs.is_empty() {
                    format!("there is no job `{named}`: nothing was handed out in the background")
                } else {
                    format!(
                        "there is no job `{named}`; the jobs of this run are {}",
                        list(jobs.iter().collect())
                    )
                }
            })
    }

    /// How a job stands, with a line for each of its executors.
    pub(super) fn job_text(&self, job: &Job) -> String {
        let live = self.live_jobs.iter().find(|l| l.id == job.id);
        let state = if job.collected {
            "collected"
        } else if live.is_some_and(|l| !l.ended()) {
            "still working"
        } else {
            "ended, waiting to be collected"
        };
        let minutes = crate::eventlog::now_ms().saturating_sub(job.started_ms) / 60_000;
        let mut text = format!(
            "- {}: {state}. Handed out at step {}, {minutes} min ago.",
            job.id, job.step
        );
        for run in self.runs_of(job) {
            let task = clip_line(bare_task(&run.task), 80);
            let follower = live.and_then(|l| l.followers.iter().find(|f| f.number == run.number));
            let how = match (&run.outcome, follower) {
                (Some(outcome), _) => format!("ended as {outcome}"),
                (None, Some(f)) if f.ended() => format!("ended as {}", f.outcome()),
                (None, Some(f)) => {
                    let last = f.summary.last_call.as_deref();
                    format!(
                        "working, replies so far: {}{}",
                        f.summary.replies,
                        last.map(|call| format!(", last call: {}", clip_line(call, 160)))
                            .unwrap_or_default()
                    )
                }
                (None, None) => "not followed".into(),
            };
            text.push_str(&format!("\n  - executor run {}, {task}: {how}", run.number));
        }
        text
    }

    /// Handles `delegate_status`. It never waits.
    pub(super) fn job_status_tool(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        self.poll_jobs()?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let shown: Vec<Job> = if args["job"].is_null() && args["id"].is_null() {
            let open = self.state.jobs.iter().filter(|j| !j.collected);
            open.cloned().collect()
        } else {
            match self.named_job(&args) {
                Ok(index) => vec![self.state.jobs[index].clone()],
                Err(problem) => {
                    self.answer(step, call, false, &problem, json!({}))?;
                    return Ok(());
                }
            }
        };
        let mut content = if shown.is_empty() {
            "No background job is waiting to be collected.".to_string()
        } else {
            let lines: Vec<String> = shown.iter().map(|job| self.job_text(job)).collect();
            lines.join("\n")
        };
        let ids: Vec<String> = shown.into_iter().map(|j| j.id).collect();
        if self.live_jobs.iter().any(|l| !l.ended()) {
            content.push_str(&format!(
                "\nWith nothing else to do, call {COLLECT_TOOL} with `wait: true` rather than looking again."
            ));
        }
        for job in &mut self.live_jobs {
            job.told |= job.ended() && ids.contains(&job.id);
        }
        // Looking again at work that did nothing since is no progress.
        self.step_learned |= std::mem::take(&mut self.job_news);
        self.answer(step, call, true, &content, json!({"jobs": ids}))?;
        Ok(())
    }

    /// Handles `delegate_collect`: gives a background job's report, merging its changes the
    /// first time. Returns an outcome when the person stopped the run meanwhile.
    pub(super) fn collect_tool(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<Option<Outcome>, SupervisorError> {
        self.log_call(step, call)?;
        self.poll_jobs()?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let index = match self.named_job(&args) {
            Ok(index) => index,
            Err(problem) => {
                self.answer(step, call, false, &problem, json!({}))?;
                return Ok(None);
            }
        };
        let id = self.state.jobs[index].id.clone();
        if let Some(at) = self.live_jobs.iter().position(|l| l.id == id) {
            let mut live = self.live_jobs.remove(at);
            let stop = args["stop"] == true;
            if stop {
                live.followers.iter_mut().for_each(Follower::stop);
            }
            let ended = if stop || args["wait"] == true {
                self.follow(&mut live.followers, !stop)?
            } else {
                live.ended()
            };
            if !ended {
                self.live_jobs.insert(at, live);
                self.step_learned |= std::mem::take(&mut self.job_news);
                let stopped = self.stop_requested();
                let why = if args["wait"] != true {
                    "It has no report yet. Go on with something else, or collect it with `wait: true` when nothing else is left to do."
                } else if stopped {
                    "The run was asked to stop, so the wait ended."
                } else if self.person_waits() {
                    "The wait ended early because the person sent you a message."
                } else {
                    "The wait ended because the run's time is used up."
                };
                let content = format!("{}\n{why}", self.job_text(&self.state.jobs[index]));
                let data = json!({"job": id, "ended": false});
                self.answer(step, call, true, &content, data)?;
                return Ok(stopped.then(Self::stopped));
            }
            let failed = self.settle_job(index, &live.followers)?;
            // What the planner stopped itself is not a failure to look into.
            if let Some(failed) = failed.filter(|_| !stop) {
                self.after_failed_handoff(&failed);
            }
        }
        let job = self.state.jobs[index].clone();
        let (ok, report) = self.job_report(&job)?;
        let content = if job.collected {
            format!("You collected {id} before, so nothing was merged now. Its report:\n\n{report}")
        } else {
            report
        };
        let numbers: Vec<u32> = job.executors.iter().map(|e| e.number).collect();
        let data = json!({"job": id, "ended": true, "executors": numbers});
        self.answer(step, call, ok, &content, data)?;
        if !job.collected {
            self.step_learned = true;
            self.mark_collected(index)?;
        }
        Ok(self.stop_requested().then(Self::stopped))
    }

    /// Merges the changes of a job whose executors have ended and keeps its report in the
    /// log. Returns how the first that failed on its own ended.
    fn settle_job(
        &mut self,
        index: usize,
        followers: &[Follower],
    ) -> Result<Option<String>, SupervisorError> {
        let step = self.steps;
        let job = self.state.jobs[index].clone();
        let settled = self.settle_batch(&job.base, followers)?;
        let runs = self.runs_of(&job);
        let seq = self.event(
            EventKind::Memory,
            json!({
                "step": step,
                "action": parallel::JOB_ENDED,
                "job": job.id,
                "ok": settled.all_done,
                "outcomes": settled.outcomes,
                "report": settled.report,
                "delegations": runs,
            }),
        )?;
        self.state.jobs[index].ended_seq = Some(seq);
        self.save()?;
        // Last, so a kill before the report is kept can merge from them again.
        self.remove_trees(step, &settled.numbers)?;
        Ok(settled.failed)
    }

    /// The report of a settled job, from the log, and whether all of its work was done.
    fn job_report(&self, job: &Job) -> Result<(bool, String), SupervisorError> {
        let kept = match job.ended_seq {
            Some(seq) => self.log.first_from(seq)?,
            None => None,
        };
        let kept = kept.filter(|e| {
            e.data["action"] == parallel::JOB_ENDED && e.data["job"] == job.id.as_str()
        });
        Ok(match kept {
            Some(event) => (
                event.data["ok"] == true,
                event.data["report"].as_str().unwrap_or_default().into(),
            ),
            None => (
                false,
                "Its report is not in the run's log any more. Look at the working tree for what it changed.".into(),
            ),
        })
    }

    fn mark_collected(&mut self, index: usize) -> Result<(), SupervisorError> {
        let id = self.state.jobs[index].id.clone();
        self.event(
            EventKind::Memory,
            json!({"step": self.steps, "action": parallel::JOB_COLLECTED, "job": id}),
        )?;
        self.state.jobs[index].collected = true;
        self.save()
    }

    /// Why the run cannot end as done yet: background work the planner has not seen the
    /// result of.
    pub(super) fn uncollected(&self) -> Option<String> {
        let open: Vec<String> = self
            .state
            .jobs
            .iter()
            .filter(|j| !j.collected)
            .map(|job| {
                let live = self.live_jobs.iter().find(|l| l.id == job.id);
                if live.is_some_and(|l| !l.ended()) {
                    format!("{} is still working", job.id)
                } else {
                    format!("{} has ended", job.id)
                }
            })
            .collect();
        (!open.is_empty()).then(|| {
            format!(
                "you have background work you have not collected ({}). Get each report with {COLLECT_TOOL}, with `wait: true` for one still working or `stop: true` for one no longer needed, look at what it did, and then finish.",
                open.join(", ")
            )
        })
    }

    /// Stops the background jobs still to settle, as the run ends, and settles them. What
    /// they did is merged, and their reports wait for a resume to collect them.
    pub(super) fn close_jobs(&mut self) -> Result<(), SupervisorError> {
        let mut live = std::mem::take(&mut self.live_jobs);
        for follower in live.iter_mut().flat_map(|l| &mut l.followers) {
            follower.stop();
        }
        for mut job in live {
            self.follow(&mut job.followers, false)?;
            if let Some(index) = self.state.jobs.iter().position(|j| j.id == job.id) {
                self.settle_job(index, &job.followers)?;
            }
        }
        Ok(())
    }

    /// Takes up the background jobs of an earlier session again: executors that outlived
    /// it are followed as before, and those that ended meanwhile are read to their end.
    pub(super) fn follow_jobs_again(&mut self, events: &[Event]) -> Result<(), SupervisorError> {
        let copied = |number: u32| {
            events
                .iter()
                .filter(|e| e.kind == EventKind::Executor && e.data["executor"] == number)
                .count()
        };
        let live: Vec<LiveJob> = self
            .unsettled_jobs()
            .map(|job| LiveJob {
                id: job.id.clone(),
                followers: job
                    .executors
                    .iter()
                    .map(|e| Follower::resumed(e, copied(e.number)))
                    .collect(),
                told: false,
            })
            .collect();
        self.live_jobs = live;
        self.poll_jobs()?;
        if self.executor.is_some() && self.launcher.is_some() {
            return Ok(());
        }
        // Resumed without executors, the run has no tool to collect with.
        self.close_jobs()?;
        for index in 0..self.state.jobs.len() {
            let job = self.state.jobs[index].clone();
            if !job.collected {
                let (_, report) = self.job_report(&job)?;
                self.pending_notes.push(format!(
                    "This run was resumed without executors, so its background job {} was ended. Its report:\n\n{report}",
                    job.id
                ));
                self.mark_collected(index)?;
            }
        }
        Ok(())
    }

    /// Tells the planner how to follow up an executor run that ended as `outcome` without
    /// finishing the work: look into it by reading, then hand out a narrower plan. The
    /// planner never takes the work over.
    pub(super) fn after_failed_handoff(&mut self, outcome: &str) {
        self.pending_notes.push(format!(
            "The executor run ended as {outcome} without finishing. {} Read the files it touched and run commands that only read to find out why, then hand out a narrower plan that says what you found and what to fix. You do not write files or run commands that change anything; executors do.",
            split_hint(outcome)
        ));
    }
}
