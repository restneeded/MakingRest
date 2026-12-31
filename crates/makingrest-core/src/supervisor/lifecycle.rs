//! Starting a supervised run, and resuming one from its log and the task store.

use super::*;

/// Starts a new supervised run. Writes the run and its tasks to the task store, logs the
/// start, runs the checks once so the first failure is on record before the model acts,
/// and then drives the model until the run ends.
pub fn start_run(
    services: Services<'_>,
    run_id: &str,
    mut contract: GoalContract,
    images: &[GoalImage],
    settings: SupervisorSettings,
) -> Result<SupervisedReport, SupervisorError> {
    contract
        .validate()
        .map_err(|e| SupervisorError::Setup(e.to_string()))?;
    for check in &contract.criteria {
        if let Some(why) = makingrest_goal::syntax_problem(&check.verifier) {
            return Err(SupervisorError::Setup(format!(
                "check #{} ({}) cannot be read by the shell: {why}",
                check.id,
                check.verifier.describe()
            )));
        }
    }
    // An executor's run inside the planner's process shares the planner's folder, which the
    // planner already keeps marked as live. One in a process of its own has its own folder,
    // and the mark is how a planner that was killed finds it again.
    let child = settings.executor_of.is_some();
    if !child {
        contract.ensure_requirements();
    }
    let _live = inbox::mark_live(settings.run_dir.as_deref().filter(|dir| {
        !child
            || dir
                .file_name()
                .is_some_and(|name| name.to_string_lossy() == run_id)
    }));
    let settings_json =
        serde_json::to_value(&settings).map_err(|e| SupervisorError::Setup(e.to_string()))?;
    services.tasks.create_run(
        run_id,
        &contract,
        &services.ctx.workdir,
        &settings.project,
        services.model.name(),
        &settings_json,
    )?;
    // The planner saved its state just before the handoff, also for an executor in a process
    // of its own, so failed visual probes are not guessed again by each new executor.
    let mut state = RunState::default();
    if let Some(of) = &settings.executor_of
        && delegate::visual_goal(&contract.goal)
        && let Some(planner) = services.tasks.run(&of.run)?
        && let Ok(seed) = serde_json::from_value::<crate::stuck::VisualGuard>(
            planner.state["stuck"]["visual"].clone(),
        )
    {
        state.stuck.visual = seed.clone();
        state.visual_seed = Some(seed);
    }
    let mut sup = Supervisor::new(services, run_id, contract, settings, state, false);
    let image_labels: Vec<&str> = images.iter().map(|i| i.label.as_str()).collect();
    sup.event(
        EventKind::RunStarted,
        json!({
            "goal": sup.contract.goal,
            // The complete machine-readable start data lets a damaged task store be
            // rebuilt without flattening visual checks or desktop/workbench settings.
            "contract": serde_json::to_value(&sup.contract).unwrap_or(Value::Null),
            "settings": settings_json,
            "model": sup.model.name(),
            "workdir": sup.ctx.workdir.display().to_string(),
            "os": std::env::consts::OS,
            "max_steps": sup.contract.max_steps,
            "max_wall_secs": sup.contract.max_wall_secs,
            "tools": sup.specs.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
            "images": image_labels,
            "checks": sup.contract.criteria.iter().map(|c| c.description.clone()).collect::<Vec<_>>(),
            "project": sup.settings.project,
            "project_id": sup.settings.project_id,
            "compact_at_tokens": sup.settings.compact_at_tokens,
            "context_window": sup.settings.context_window,
            "research": sup.settings.research,
            "profile": sup.state.tool_profile.as_ref().map(profile_event),
            "desktop": sup.desktop.as_deref().map(|d| json!({
                "backend": d.backend(),
                "scope": d.settings().scope.approvals,
                "allow_control": d.allow_control(),
            })),
            "judge": sup.judge.as_deref().map(|j| j.name().to_string()),
            "executor": sup.executor.as_deref().map(|m| m.name().to_string()),
            "executor_of": sup.settings.executor_of,
            "game_id": sup.state.game_id,
            "game": sup.state.game_name,
            "game_dir": sup.settings.game_dir,
            "target_hash": sup.state.target_hash,
            "workbench_mode": sup.settings.workbench.as_ref().map(|w| w.mode.as_str()),
        }),
    )?;
    // An executor's plan, from its handoff, is its own plan: shown, and marked as it works.
    if sup.settings.executor_of.is_some() {
        sup.state.plan = delegate::goal_actions(&sup.contract.goal)
            .into_iter()
            .map(|action| PlanStep {
                title: action,
                detail: String::new(),
                checks: Vec::new(),
                owns: Vec::new(),
                actions: Vec::new(),
                needs: Vec::new(),
                status: StepStatus::Pending,
            })
            .collect();
        if let Some(first) = sup.state.plan.first_mut() {
            first.status = StepStatus::Running;
            sup.event(
                EventKind::Plan,
                delegate::plan_event(&sup.state.plan, "handoff"),
            )?;
        }
    }
    let goal_text = sup.goal_message()?;
    let image_files: Vec<String> = images
        .iter()
        .filter_map(|i| i.file.as_ref().map(|f| f.display().to_string()))
        .collect();
    sup.event(
        EventKind::UserMessage,
        json!({ "from": "user", "text": goal_text, "images": image_labels, "image_files": image_files }),
    )?;
    sup.messages.push(Message::user_with_images(
        goal_text,
        images.iter().map(|i| i.url.clone()).collect(),
    ));

    // The planner's run already did this upkeep for an executor's.
    let report = if child {
        Default::default()
    } else {
        sup.memory.consolidate()?
    };
    if !report.is_empty() {
        sup.event(
            EventKind::Memory,
            json!({"action": "consolidated", "report": format!("{report:?}")}),
        )?;
    }
    if !child
        && sup.settings.memory.scan_project
        && let Some(project_id) = sup.settings.project_id.clone()
    {
        let root = makingrest_memory::ProjectIdentity::resolve(&sup.ctx.workdir).root;
        if let Some(data) =
            memory_glue::maybe_scan(&mut *sup.memory, &sup.run_id, &project_id, &root)?
        {
            sup.event(EventKind::Memory, data)?;
        }
    }
    if !child && sup.settings.memory.curate != makingrest_memory::CurateLevel::Off {
        let root = sup.project_root();
        let project = sup.settings.project_id.clone();
        if let Some(data) =
            memory_glue::sweep_at_start(&mut *sup.memory, project.as_deref(), root.as_deref())?
        {
            sup.event(EventKind::Memory, data)?;
        }
    }
    if !child {
        sup.make_repo_for_checkpoints()?;
    }
    let seq = sup.log.len().saturating_sub(1);
    sup.checkpoint(None, seq)?;

    let mut early = None;
    if !sup.contract.criteria.is_empty() {
        let (changed_at, round) = sup.before_checks();
        let (all, report) = sup.verify("start", false)?;
        if all {
            early = sup.end_if_proven(
                "start",
                "Every check already passed before the first step.",
                changed_at,
                round,
            )?;
        } else {
            sup.pending_notes.push(format!(
                "Before you started, the runtime ran the checks.\n{report}"
            ));
            // A kill before the first step's save must not lose which ones passed.
            if !sup.state.passed_at_start.is_empty() {
                sup.save()?;
            }
        }
    }
    if early.is_none() {
        if !sup.card.text.is_empty() {
            let card = sup.card.clone();
            sup.state.budget.used += card.tokens;
            sup.note_injection(InjectionPhase::Start, &card.text, &card.rows)?;
        }
        let game_room = GAME_BRIEF_TOKENS.min(
            sup.settings
                .memory
                .budgets
                .start
                .saturating_sub(sup.card.tokens),
        );
        sup.reuse_artifacts()?;
        let game_tokens = sup
            .maybe_inject_game_brief(game_room)?
            .map_or(0, |brief| brief.tokens);
        let room = sup
            .settings
            .memory
            .budgets
            .start
            .saturating_sub(sup.card.tokens + game_tokens)
            .min(GOAL_TOKENS);
        let briefing = sup.goal_briefing(room, GOAL_RECORDS)?;
        if !briefing.is_empty() {
            sup.note_injection(InjectionPhase::Start, &briefing.text, &briefing.rows)?;
            sup.pending_notes.push(briefing.text);
        }
        sup.flush_notes()?;
    }
    sup.finish(early)
}

/// Continues a run from its event log and the task store. Tool calls that never got a
/// result are answered as interrupted, every check is run again (including ones that had
/// passed, since the kill may have landed mid change), and the model picks up where the
/// conversation left off. `max_steps` and `max_wall_secs` replace the stored budgets when
/// given, and either new limit is saved with the run. Both budgets count the whole run,
/// so a run that exhausted one needs a larger limit to do more work after a resume.
pub fn resume_run(
    services: Services<'_>,
    run_id: &str,
    events: &[Event],
    settings: SupervisorSettings,
    max_steps: Option<u32>,
    max_wall_secs: Option<u64>,
) -> Result<SupervisedReport, SupervisorError> {
    // A check's change is logged before it is stored, so a kill in between is made good.
    let mut late_updates = Vec::new();
    for event in events.iter().filter(|e| e.kind == EventKind::CheckUpdated) {
        if let Ok(mut update) = serde_json::from_value::<CheckUpdate>(event.data.clone()) {
            update.event_seq = event.seq;
            update.at_ms = event.at_ms;
            if services.tasks.update_check(run_id, &update)? {
                late_updates.push(update.task);
            }
        }
    }
    let record = services
        .tasks
        .run(run_id)?
        .ok_or_else(|| SupervisorError::Setup(format!("the task store has no run `{run_id}`")))?;
    // A message waiting for an ended run continues it as a follow up.
    let queued = settings
        .run_dir
        .as_deref()
        .map_or(0, |dir| inbox::pending(dir).len());
    // A run that ended done, resumed with no message, is one the person wants carried on:
    // it goes on rather than ending again as soon as its checks pass.
    let reopened =
        (record.status.is_done() || record.status == RunStatus::NeedsReview) && queued == 0;
    let carry_on = queued > 0 || reopened;
    if settings.run_dir.as_deref().is_some_and(inbox::is_live) {
        return Err(SupervisorError::Setup(format!(
            "run `{run_id}` is running right now. Send it a message with `makingrest say` instead."
        )));
    }
    let _live = inbox::mark_live(settings.run_dir.as_deref());
    let mut contract = record.contract.clone();
    if let Some(steps) = max_steps {
        contract.max_steps = steps;
    }
    if let Some(secs) = max_wall_secs {
        contract.max_wall_secs = secs;
    }
    // A run from before the ledger gets one now.
    let derived = settings.executor_of.is_none() && contract.ensure_requirements();
    let mut state: RunState = serde_json::from_value(record.state.clone()).unwrap_or_default();
    state
        .passed_at_start
        .retain(|id| !late_updates.contains(id));
    let (game, target) = (state.game_id.clone(), state.target_hash.clone());
    if settings.game_id.is_some() && settings.game_id != state.game_id {
        state.game_id = if settings.game_id.as_deref() == Some("none") {
            None
        } else {
            settings.game_id.clone()
        };
        state.game_name = None;
        state.target_hash = None;
        state.game_brief = None;
        state.game_brief_key = None;
    }
    for event in events {
        parallel::note_job(&mut state.jobs, &mut state.delegations, event);
    }
    if record.status == RunStatus::Stuck {
        // A person has had a look. Give the ladder a fresh start.
        state.ladder.reset();
    }
    if carry_on {
        state.audit_rejections = 0;
        state.early_audits = 0;
    }
    let mut sup = Supervisor::new(services, run_id, contract, settings, state, true);
    sup.update_active_target_since(game, target)?;
    sup.prompt_for_kept_engine();
    let replayed = replay(events, &sup.system);
    sup.messages = replayed.messages;
    sup.runtime_messages = replayed.runtime;
    sup.steps = replayed.steps;
    for event in events {
        sup.log.recorder.note(event.seq, event.kind, &event.data);
    }
    if max_steps.is_some() || max_wall_secs.is_some() || derived {
        // Keep new limits for later resumes too.
        let stored = serde_json::to_value(&sup.contract)
            .map_err(|e| SupervisorError::Setup(e.to_string()))?;
        sup.tasks.save_contract(run_id, &stored)?;
    }
    sup.tool_calls = replayed.tool_calls;
    sup.prior_elapsed = replayed.elapsed;
    // The log is the record of what was spent. Take the totals from it, so a kill between
    // a reply and the state save loses nothing.
    sup.state.tokens = totals_from_events(events);
    sup.tasks.set_run_status(run_id, RunStatus::Running, None)?;
    sup.event(
        EventKind::RunResumed,
        json!({
            "session": replayed.sessions + 1,
            "steps": sup.steps,
            "tool_calls": sup.tool_calls,
            "prior_elapsed_ms": replayed.elapsed.as_millis() as u64,
            "interrupted": replayed.interrupted.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
            "model": sup.model.name(),
            "game_id": sup.state.game_id,
            "game": sup.state.game_name,
            "game_dir": sup.settings.game_dir,
            "workdir": sup.ctx.workdir.display().to_string(),
            "target_hash": sup.state.target_hash,
        }),
    )?;
    if derived {
        sup.event(
            EventKind::Requirements,
            json!({"action": "derived", "requirements": sup.contract.requirements}),
        )?;
    }
    // After the resume is logged, so the time the run was stopped does not count as its own.
    sup.reuse_artifacts()?;
    sup.refresh_game_memory()?;
    for call in &replayed.interrupted {
        sup.answer(
            sup.steps,
            call,
            false,
            INTERRUPTED,
            json!({"interrupted": true}),
        )?;
    }
    // The replay brings back every screenshot since the last reset. Dropping the old ones
    // waits until each call has its result, and comes before anything counts their tokens.
    prune_screenshots(&mut sup.messages);
    sup.settle_interrupted_delegation()?;
    sup.follow_jobs_again(events)?;
    let open_claim = sup.tasks.open_claim(run_id)?;
    let has_checks = !sup.contract.criteria.is_empty();
    let (changed_at, round) = sup.before_checks();
    let mut all = true;
    if has_checks {
        let (passed, report) = sup.verify("resume", true)?;
        all = passed;
        sup.pending_notes.push(if reopened {
            format!("The runtime ran the checks again.\n{report}")
        } else {
            format!(
                "This run was stopped and has now been resumed. The runtime ran the checks again.\n{report}"
            )
        });
    }
    // The kill may have come between a claim and its verdict. It is settled now, as it
    // would have been then, unless the person has asked for more since.
    let early = match open_claim {
        Some(claim) if !all => {
            sup.tasks.settle_claim(claim.id, "rejected")?;
            None
        }
        Some(claim) if carry_on || sup.uncollected().is_some() => {
            sup.tasks.settle_claim(claim.id, "superseded")?;
            None
        }
        Some(claim) => sup.settle_by_audit(claim.id, claim.summary, changed_at, round)?,
        None if has_checks && all && !carry_on => sup.end_if_proven(
            "resume",
            "Every check passed when the run was resumed.",
            changed_at,
            round,
        )?,
        None => None,
    };
    if reopened {
        sup.pending_notes.push(format!(
            "The person resumed this run after it ended as {}, so they want it carried on. Look over the goal and the work as it stands: finish what is left undone, fix what is wrong or weak, and finish again when the work is truly done.",
            record.status.as_str()
        ));
        if record.status == RunStatus::NeedsReview
            && let Some(why) = &record.detail
        {
            sup.pending_notes
                .push(format!("What was left for the person to review:\n{why}"));
        }
    }
    if early.is_none() {
        sup.flush_notes()?;
    }
    sup.finish(early)
}
