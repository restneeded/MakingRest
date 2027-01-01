//! Building a supervisor: its tools, its system prompt, and the state it starts with.

use super::*;

impl<'a> Supervisor<'a> {
    /// `resumed` is whether the run goes on from an earlier session. Its `state` cannot
    /// say so, since one from an older version may lack the profile.
    pub(super) fn new(
        services: Services<'a>,
        run_id: &str,
        contract: GoalContract,
        settings: SupervisorSettings,
        state: RunState,
        resumed: bool,
    ) -> Self {
        let planner = services.executor.is_some();
        let mut specs = services.tools.specs();
        specs.retain(|s| s.name != VERIFY_TOOL && s.name != NOTE_TOOL && s.name != SEARCH_TOOL);
        if planner {
            // The executors run the commands and tool calls. The planner plans them and
            // checks the work: it keeps finish, web research, read_file, and the shell for
            // commands that only read, for as many steps as it likes. It never writes.
            specs.retain(|s| {
                !EXECUTOR_ONLY.contains(&s.name.as_str()) && planner_tool_kept(&s.name)
            });
            for spec in &mut specs {
                if spec.name == "shell" {
                    spec.description = PLANNER_SHELL.to_string();
                } else if spec.name == "workbench" {
                    spec.description = PLANNER_WORKBENCH.to_string();
                }
            }
        }
        specs.extend(runtime_specs(!contract.criteria.is_empty()));
        let parallel = specs.iter().any(|s| s.name == parallel::PARALLEL_TOOL);
        let screen = if planner {
            // The planner hands desktop work to the executor, so it gets no desktop tools.
            specs.extend(delegate::planner_specs());
            // Side by side work gives each executor a copy of the repository, since file
            // ownership does not constrain shell writes; a folder outside git is made a
            // repository first.
            // The screen is not shared: side by side executors run without the mouse and
            // keyboard, and desktop work goes through delegate.
            let side_by_side = services.launcher.is_some();
            if side_by_side {
                specs.push(parallel::spec());
                parallel::offer_background(&mut specs);
            }
            ScreenInput::Planner {
                control: services
                    .desktop
                    .as_deref()
                    .map(DesktopSession::allow_control),
                side_by_side,
                paired: services
                    .desktop
                    .as_deref()
                    .is_some_and(DesktopSession::paired),
            }
        } else if let Some(desktop) = services.desktop.as_deref() {
            specs.extend(desktop.specs());
            ScreenInput::Desktop(desktop.prompt())
        } else {
            ScreenInput::None
        };
        let asks_planner = services.planner.is_some();
        if asks_planner {
            specs.extend(delegate::executor_specs());
        }
        // Marking is for a task that came with a plan. Offered without one, models called
        // it anyway and were told there was nothing to mark.
        let marks_plan =
            settings.executor_of.is_some() && contract.goal.contains(delegate::PLAN_MARKER);
        if marks_plan {
            specs.push(delegate::mark_spec());
        }
        let profile_control = settings
            .desktop
            .as_ref()
            .is_some_and(|d| d.scope.allow_control);
        let mut workbench = settings
            .workbench
            .as_ref()
            .map(prompt_memo::workbench_inputs);
        // An engine the goal plainly declares is in the prompt and the profile from the
        // first request. An executor's goal quotes its planner's, so it is not read here.
        // The settings stay as they are: the hint is not a stored choice.
        if !resumed
            && settings.executor_of.is_none()
            && !asks_planner
            && let Some(wb) = workbench.as_mut().filter(|wb| wb.enabled)
            && let Some(profile) = prompting::initial_profile(Some(wb), profile_control)
            && let Some(hinted) = prompting::with_declared_engine(&profile, &contract.goal)
        {
            wb.profile = Some(hinted);
        }
        let stable = prompt_memo::stable(
            StableInputs {
                workdir: prompt_memo::spelled(&services.ctx.workdir),
                planner,
                game_dir: settings.game_dir.as_deref().map(prompt_memo::spelled),
                workbench,
                profile_control,
                screen,
                parallel,
                asks_planner,
                marks_plan,
            },
            stable_prompt,
        );
        let mut base_prompt = stable.text.to_string();
        // A goal that draws on the game's view has its planner stage the work, or the model
        // itself when it works alone. It depends on the goal and on what the person has
        // asked for since, so it stays out of the stable text, and comes before the guarded
        // section so that one can still be taken off the end.
        let stages_for = if planner {
            Some(delegate::StagesFor::Planner)
        } else if settings.executor_of.is_none() && !asks_planner {
            Some(delegate::StagesFor::Alone)
        } else {
            None
        };
        if let Some(reader) = stages_for {
            let stages = delegate::visual_stages_of(&contract.goal).max(state.visual_follow_up);
            base_prompt.push_str(&stages_section(reader, stages));
        }
        // An executor in a process of its own may have no planner to ask, so this goes by its
        // mark, as its output limits do.
        if settings.executor_of.is_some() {
            base_prompt.push_str("\n\n");
            base_prompt.push_str(delegate::EXECUTOR_CONCISE);
        }
        // Last, so a change of executor during the run can add it or take it off again.
        if services
            .executor
            .as_deref()
            .is_some_and(|e| e.capabilities().guarded)
        {
            base_prompt.push_str(&guarded_section());
        }
        let mut prompt = base_prompt.clone();
        let scope = Scope::Project(
            settings
                .project_id
                .clone()
                .unwrap_or_else(|| settings.project.clone()),
        );
        let platform = PlatformTag::current();
        let mut state = state;
        let game_disabled = settings.game_id.as_deref() == Some("none");
        if game_disabled {
            state.game_id = None;
            state.game_name = None;
            state.game_brief = None;
            state.game_brief_key = None;
        }
        // A selected game preloads its profile and current target before the first call. A
        // resumed run goes by the game its state carries.
        let game_id = state
            .game_id
            .clone()
            .or_else(|| settings.game_id.clone().filter(|_| !game_disabled));
        if let Some(gid) = game_id
            && let Ok(Some(game)) = services.memory.game_profile(&gid)
        {
            state.game_id = Some(game.id.clone());
            state.game_name = Some(game.name);
            if state.target_hash.is_none()
                && let Ok(Some(target)) = services.memory.game_current_target(&game.id)
            {
                state.target_hash = Some(target.target_hash);
            }
        }
        // Also on a resume whose game changed, and for an executor whose target is not its
        // planner's.
        state.bind_visual_target();
        // The card goes in the system message once, so it is byte identical on every
        // request of the run. A card that cannot be built is left out rather than
        // stopping the run.
        let card = services
            .memory
            .project_card(&scope, platform)
            .unwrap_or_default();
        let card = if card.tokens <= settings.memory.budgets.start {
            card
        } else {
            Card::default()
        };
        if !card.text.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(&card.text);
        }
        state.in_card = card.rows.iter().map(|(id, _)| id.0).collect();
        if state.budget.cap == 0 {
            state.budget = RunBudget::new(
                settings
                    .memory
                    .budgets
                    .run
                    .min(run_cap(settings.context_window)),
            );
        }
        let system = Message::system(prompt);
        let quirks_dir = settings
            .run_dir
            .as_deref()
            .and_then(crate::quirks::state_dir_of)
            .map(Path::to_path_buf);
        let known = quirks_dir
            .as_deref()
            .map(|dir| crate::quirks::load(dir, services.model.name()))
            .unwrap_or_default();
        let mut settings = settings;
        if let Some(window) = known.context_window {
            settings.compact_at_tokens =
                compaction_threshold(settings.compact_at_tokens, Some(window as usize));
        }
        // Seed the tool profile from the stored workbench settings when this is a fresh
        // or pre-profile run; a resumed run keeps the profile its state already carries.
        if state.tool_profile.is_none() {
            if let Some(profile) = stable.profile {
                state.tool_profile_key = Some(profile_key(&profile));
                state.tool_profile = Some(profile);
            }
        } else {
            state.tool_profile_key = state.tool_profile.as_ref().map(profile_key);
        }
        Self {
            model: ModelSlot::Given(services.model),
            desktop: services.desktop,
            judge: services.judge,
            reflector: services.reflector,
            executor: services.executor,
            own_executor: None,
            planner: services.planner,
            launcher: services.launcher,
            live_jobs: Vec::new(),
            job_news: false,
            stop: services.stop,
            pending_images: Vec::new(),
            prefetched: HashMap::new(),
            refused_handoff: None,
            tree_at: None,
            step_screen: None,
            tools: services.tools,
            ctx: services.ctx,
            log: recorder::RecordedLog::new(services.log),
            tried_diagnostics: Default::default(),
            tasks: services.tasks,
            memory: services.memory,
            run_id: run_id.to_string(),
            scope,
            platform,
            card,
            base_prompt,
            stages_for,
            contract,
            settings,
            state,
            messages: vec![system.clone()],
            runtime_messages: Vec::new(),
            system,
            specs,
            seen_actions: Default::default(),
            step_learned: false,
            reply_text: String::new(),
            check_reused: std::cell::Cell::new(false),
            only_unproven: false,
            steps: 0,
            tool_calls: 0,
            session_start: Instant::now(),
            prior_elapsed: Duration::ZERO,
            pending_notes: Vec::new(),
            carried_to: Default::default(),
            looked_up: Default::default(),
            consult: None,
            reported_tokens: 0,
            reads: HashMap::new(),
            text_only: known.no_images,
            image_limit: known.image_limit,
            image_retries: 0,
            length_retries: 0,
            quirks_dir,
            trimmed_at: 0,
            answering_person: false,
            last_answer: None,
            vague_let_through: false,
        }
    }
}
