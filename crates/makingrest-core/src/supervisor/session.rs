//! The run's session: model changes, its prompts and saved state, and what it asks memory.

use super::*;

impl<'a> Supervisor<'a> {
    /// Takes a change of the run's own model the person asked for (`makingrest
    /// set-planner` or the app) while the run went. The conversation carries on with the
    /// new model from this step, and a resume keeps it.
    pub(super) fn take_planner_change(&mut self) -> Result<(), SupervisorError> {
        if self.settings.executor_of.is_some() {
            return Ok(());
        }
        let Some(spec) = self
            .settings
            .run_dir
            .as_deref()
            .and_then(inbox::take_planner_model)
        else {
            return Ok(());
        };
        let made = match self.launcher {
            Some(launcher) => launcher.planner_model(&spec),
            None => Err("this run cannot change its model while it goes".into()),
        };
        let role = if self.executor.is_some() {
            "planner"
        } else {
            "model"
        };
        match made {
            Ok(changed) => {
                let old = self.model.name().to_string();
                let name = changed.model.name().to_string();
                self.model = ModelSlot::Changed(changed.model);
                self.settings.model_spec = Some(spec.clone());
                self.settings.context_window = changed.context_window;
                let known = self
                    .settings
                    .run_dir
                    .as_deref()
                    .and_then(crate::quirks::state_dir_of)
                    .map(|dir| crate::quirks::load(dir, &name))
                    .unwrap_or_default();
                self.settings.compact_at_tokens = match known.context_window {
                    Some(window) => {
                        compaction_threshold(changed.compact_at_tokens, Some(window as usize))
                    }
                    None => changed.compact_at_tokens,
                };
                self.text_only = known.no_images;
                self.image_limit = known.image_limit;
                if self.text_only {
                    strip_images(&mut self.messages, 0);
                }
                let stored = serde_json::to_value(&self.settings)
                    .map_err(|e| SupervisorError::Setup(e.to_string()))?;
                self.tasks.save_settings(&self.run_id, &stored)?;
                self.event(
                    EventKind::Settings,
                    json!({
                        "planner": spec,
                        "model": name,
                        "role": role,
                        "compact_at_tokens": self.settings.compact_at_tokens,
                        "context_window": self.settings.context_window,
                        "step": self.steps,
                    }),
                )?;
                if name != old {
                    self.pending_notes.push(format!(
                        "The person changed the model that runs this conversation from {old} to {name}. Carry on from where the run is."
                    ));
                }
            }
            Err(error) => {
                // The request already stored the new spec; put back the one in use.
                let stored = serde_json::to_value(&self.settings)
                    .map_err(|e| SupervisorError::Setup(e.to_string()))?;
                self.tasks.save_settings(&self.run_id, &stored)?;
                self.event(
                    EventKind::Settings,
                    json!({"planner": spec, "role": role, "error": error, "step": self.steps}),
                )?;
            }
        }
        Ok(())
    }

    /// Takes a change of executor model the person asked for (`makingrest set-executor`
    /// or the app) while the run went. Executors started from now on run on it, in this
    /// process and side by side, and a resume keeps it.
    pub(super) fn take_executor_change(&mut self) -> Result<(), SupervisorError> {
        if self.settings.executor_of.is_some() || self.executor.is_none() {
            return Ok(());
        }
        let Some(spec) = self
            .settings
            .run_dir
            .as_deref()
            .and_then(inbox::take_executor_model)
        else {
            return Ok(());
        };
        // Already the one in use, as after a resume that read the stored settings the
        // request had already changed: nothing to do, and nothing to tell.
        if self.settings.executor_spec.as_deref() == Some(spec.as_str()) {
            return Ok(());
        }
        let made = match self.launcher {
            Some(launcher) => launcher.executor_model(&spec),
            None => Err("this run cannot change its executor while it goes".into()),
        };
        match made {
            Ok(model) => {
                let name = model.name().to_string();
                let guarded = model.capabilities().guarded;
                self.own_executor = Some(model);
                self.settings.executor_spec = Some(spec.clone());
                let stored = serde_json::to_value(&self.settings)
                    .map_err(|e| SupervisorError::Setup(e.to_string()))?;
                self.tasks.save_settings(&self.run_id, &stored)?;
                self.event(
                    EventKind::Settings,
                    json!({"executor": spec, "model": name, "step": self.steps}),
                )?;
                self.pending_notes.push(format!(
                    "The person changed the executor model to {name}. Executors you hand work to from now on run on it; one already working keeps its model."
                ));
                self.brief_for_executor(guarded);
            }
            Err(error) => {
                // The request already stored the new spec; put back the one in use.
                let stored = serde_json::to_value(&self.settings)
                    .map_err(|e| SupervisorError::Setup(e.to_string()))?;
                self.tasks.save_settings(&self.run_id, &stored)?;
                self.event(
                    EventKind::Settings,
                    json!({"executor": spec, "error": error, "step": self.steps}),
                )?;
            }
        }
        Ok(())
    }

    /// Makes the system prompt fit an executor that is `guarded` or not, and tells the
    /// planner when that changed. The note is what it goes by for now: the conversation
    /// keeps its first message until it is compacted, so the provider's cache still holds.
    pub(super) fn brief_for_executor(&mut self, guarded: bool) {
        let section = guarded_section();
        let base = match self.base_prompt.strip_suffix(&section) {
            Some(base) if !guarded => base.to_string(),
            None if guarded => format!("{}{section}", self.base_prompt),
            _ => return,
        };
        self.base_prompt = base;
        self.system = Message::system(self.prompt_with_card(&self.card));
        self.pending_notes
            .push(delegate::guarded_change_note(guarded));
    }

    /// Adds the visual stages once the goal and the person's messages together call for more
    /// of them than the run has. A message never takes stages away. As in
    /// `brief_for_executor`, the note is what the model goes by until the conversation is
    /// compacted, and what it was told so far stays as it was.
    pub(super) fn stage_follow_up(&mut self) {
        let Some(reader) = self.stages_for else {
            return;
        };
        let had = delegate::visual_stages_of(&self.contract.goal).max(self.state.visual_follow_up);
        let asked = format!(
            "{}\n{}",
            self.contract.goal,
            self.state.person_messages.join("\n")
        );
        let stages = delegate::visual_stages_of(&asked).max(had);
        let Some(visibility) = stages.filter(|_| stages > had) else {
            return;
        };
        let guarded = guarded_section();
        let (base, tail) = match self.base_prompt.strip_suffix(&guarded) {
            Some(base) => (base, guarded.as_str()),
            None => (self.base_prompt.as_str(), ""),
        };
        let base = base
            .strip_suffix(&stages_section(reader, had))
            .unwrap_or(base);
        self.base_prompt = format!("{base}{}{tail}", stages_section(reader, stages));
        self.system = Message::system(self.prompt_with_card(&self.card));
        self.state.visual_follow_up = stages;
        self.pending_notes.push(delegate::visual_follow_up_note(
            &delegate::visual_stages_prompt(reader, visibility),
            had.is_some(),
        ));
    }

    /// Makes the system prompt of a resumed run name the engine its profile has. The prompt
    /// was built from the settings, which do not hold an engine the run was told or found.
    /// Called before the first request, once the profile fits the game and target.
    pub(super) fn prompt_for_kept_engine(&mut self) {
        let (Some(wb), Some(profile)) = (&self.settings.workbench, &self.state.tool_profile) else {
            return;
        };
        if !wb.enabled
            || prompting::initial_profile(Some(wb), false)
                .is_some_and(|p| p.engine == profile.engine)
        {
            return;
        }
        let mut kept = wb.clone();
        kept.profile = Some(profile.clone());
        self.base_prompt = self.base_prompt.replacen(
            &makingrest_wbcore::prompt(wb),
            &makingrest_wbcore::prompt(&kept),
            1,
        );
        self.system = Message::system(self.prompt_with_card(&self.card));
    }

    /// The system prompt with `card` after it.
    pub(super) fn prompt_with_card(&self, card: &Card) -> String {
        let mut prompt = self.base_prompt.clone();
        if !card.text.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(&card.text);
        }
        prompt
    }

    pub(super) fn save(&mut self) -> Result<(), SupervisorError> {
        let state = serde_json::to_value(&self.state)
            .map_err(|e| SupervisorError::Setup(format!("could not save run state: {e}")))?;
        self.tasks.save_state(&self.run_id, &state)?;
        Ok(())
    }

    pub(super) fn goal_message(&self) -> Result<String, SupervisorError> {
        let tasks = self.tasks.tasks(&self.run_id)?;
        let mut text = format!("Goal: {}\n\n", self.contract.goal);
        if tasks.is_empty() && self.contract.requirements.is_empty() {
            text.push_str(
                "There are no automatic checks for this goal, so the run ends when you call finish.",
            );
        } else if tasks.is_empty() {
            text.push_str(
                "There are no automatic checks for this goal, so the person reviews the result after you call finish.",
            );
        } else {
            text.push_str("Checks. The run ends only when every one of these passes:");
            for task in tasks {
                let status = match task.status {
                    TaskStatus::Open => "open",
                    TaskStatus::Verified => "passed",
                };
                text.push_str(&format!("\n{}. {} [{status}]", task.id, task.description));
            }
        }
        let ledger = self.tasks.requirements(&self.run_id)?;
        if !ledger.is_empty() {
            text.push_str("\n\nWhat the goal asks for, and what shows that each is met:");
            for item in ledger {
                text.push_str(&format!(
                    "\n- {} [{}, needs {}]",
                    item.requirement.text,
                    item.status.as_str(),
                    item.requirement.proof.describe()
                ));
            }
        }
        Ok(text)
    }

    /// The first check that has not passed, or 0 when there is none.
    pub(super) fn current_criterion(&self) -> Result<u32, SupervisorError> {
        Ok(self
            .tasks
            .tasks(&self.run_id)?
            .into_iter()
            .find(|t| t.status == TaskStatus::Open)
            .map_or(0, |t| t.id))
    }

    /// A briefing for the goal as a whole: what memory knows that matches the goal, the
    /// open criterion, the latest failure, and the paths touched lately, within
    /// `max_tokens` and `max_records` and the run cap.
    pub(super) fn goal_briefing(
        &mut self,
        max_tokens: usize,
        max_records: usize,
    ) -> Result<Rendered, SupervisorError> {
        let open = self.state.open_failures.last().cloned();
        let criterion = self.current_criterion()?;
        let mut text = self.memory_focus().to_string();
        if let Some(task) = self
            .tasks
            .tasks(&self.run_id)?
            .into_iter()
            .find(|t| t.id == criterion)
        {
            text.push(' ');
            text.push_str(&task.description);
        }
        if let Some(open) = &open {
            text.push(' ');
            text.push_str(&open.key);
        }
        let query = self.memory_query(
            text,
            open.map(|o| Fingerprint::from_normalized(o.fingerprint)),
        );
        let briefing = self.memory.briefing(&query)?;
        Ok(self.render_fresh(&briefing, BRIEFING_HEADER, max_tokens, max_records))
    }

    /// A retrieval query for this run: its scope, platform, the paths touched lately, the
    /// active game and target, and for an executor with an area, the files it owns.
    pub(super) fn memory_query(&self, mut text: String, fingerprint: Option<Fingerprint>) -> Query {
        let step = self.steps;
        let mut paths: Vec<String> = self
            .state
            .touched
            .iter()
            .filter(|(_, s)| step.saturating_sub(*s) < TOUCHED_STEPS)
            .map(|(p, _)| p.clone())
            .collect();
        for owned in goal_area(&self.contract.goal) {
            if !paths.contains(&owned) {
                paths.push(owned);
            }
        }
        if let Some(name) = &self.state.game_name
            && !text.to_lowercase().contains(&name.to_lowercase())
        {
            text.push_str(&format!(" game {name}"));
        }
        let mode = self.workbench_mode();
        if let Some(mode) = &mode {
            text.push_str(&format!(" {mode}"));
        }
        Query {
            text,
            fingerprint,
            scope: Some(self.scope.clone()),
            platform: Some(self.platform),
            paths,
            game_id: self.state.game_id.clone(),
            target_hash: self.state.target_hash.clone(),
            mode,
            ..Query::default()
        }
    }
}
