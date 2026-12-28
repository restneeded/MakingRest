//! Ending a run: confirming wins, curating what memory keeps, and the debrief.

use super::*;

impl<'a> Supervisor<'a> {
    /// Run end capture: confirms that each pending win's check still holds, stages the
    /// wins that did, distills the scratch block, and promotes the run's candidates.
    pub(super) fn capture_at_end(&mut self, outcome: &Outcome) -> Result<(), SupervisorError> {
        let mut holds = BTreeMap::new();
        let tasks = self.tasks.tasks(&self.run_id)?;
        let timeout = Duration::from_secs(self.settings.verify_timeout_secs);
        for criterion in self.state.capture.criteria_to_confirm() {
            if criterion == 0 {
                let done = matches!(
                    outcome,
                    Outcome::Verified { .. }
                        | Outcome::Finished { .. }
                        | Outcome::NeedsReview { .. }
                );
                holds.insert(0, done);
                continue;
            }
            let Some(task) = tasks.iter().find(|t| t.id == criterion) else {
                holds.insert(criterion, false);
                continue;
            };
            let (held, how) = if task.status != TaskStatus::Verified {
                (false, "open")
            } else if self.state.capture.held_since_verified(criterion) {
                (true, "nothing changed since it passed")
            } else if let Verifier::Command { .. } = &task.verifier {
                let passed = self
                    .run_check(&task.verifier, timeout)
                    .map(|v| v.passed)
                    .unwrap_or(false);
                (passed, "ran again at run end")
            } else {
                (true, "passed earlier and cannot be rerun cheaply")
            };
            self.event(
                EventKind::Memory,
                json!({"step": self.steps, "action": "win_check_confirmed", "task": criterion, "held": held, "how": how}),
            )?;
            holds.insert(criterion, held);
        }
        self.update_active_target()?;
        let project = self.project_key();
        let seq = self.log.len().saturating_sub(1);
        let game_id = self.state.game_id.clone();
        let target_hash = self.state.target_hash.clone();
        let menu_template = self
            .settings
            .workbench
            .as_ref()
            .and_then(|w| w.menu_template.clone());
        let events = {
            let mut ctx = Ctx {
                store: &mut *self.memory,
                run_id: &self.run_id,
                project_id: project.as_deref(),
                game_id: game_id.as_deref(),
                target_hash: target_hash.as_deref(),
                step: self.steps,
                seq,
                switches: self.settings.memory,
            };
            let mut events = Vec::new();
            if let Some(template) = menu_template {
                events.extend(self.state.capture.on_menu_template(&mut ctx, &template)?);
            }
            events.extend(self.state.capture.finish(&mut ctx, &holds)?);
            events
        };
        self.memory_events(events)?;

        let verified = matches!(outcome, Outcome::Verified { .. });
        let level = self.settings.memory.curate;
        let root = self.project_root();
        let model: &mut dyn ModelProvider = match self.reflector.as_mut() {
            Some(reflector) => &mut **reflector,
            None => &mut *self.model,
        };
        let mut reflector = ModelReflector(model);
        // An executor's run skips the model reflection: it would cost a model call for
        // every handoff, and the planner's run reflects at its own end.
        let child = self.settings.executor_of.is_some();
        let reflector: Option<&mut dyn makingrest_memory::Reflector> = match level {
            makingrest_memory::CurateLevel::Balanced | makingrest_memory::CurateLevel::Model
                if !child =>
            {
                Some(&mut reflector)
            }
            _ => None,
        };
        let events = curate_run_end(
            &mut *self.memory,
            &self.run_id,
            project.as_deref(),
            self.steps,
            verified,
            level,
            reflector,
            root.as_deref(),
        )?;
        self.memory_events(events)?;
        if let Some(game_id) = &game_id {
            self.memory
                .link_run_records_to_game(&self.run_id, game_id, target_hash.as_deref())?;
        }
        Ok(())
    }

    /// The project folder, for re checking facts, when the run has a project id.
    pub(super) fn project_root(&self) -> Option<PathBuf> {
        self.settings
            .project_id
            .as_ref()
            .map(|_| makingrest_memory::ProjectIdentity::resolve(&self.ctx.workdir).root)
    }

    /// The tier 1 candidate pass during the run.
    pub(super) fn curate_now(&mut self, why: &str) -> Result<(), SupervisorError> {
        if let Some(data) = curate_checkpoint(&mut *self.memory, &self.run_id, self.steps, why)? {
            self.event(EventKind::Memory, data)?;
        }
        Ok(())
    }

    /// Writes what this run learned back into memory, so the next run starts higher up,
    /// and logs the insights and any change it suggests for a person to review.
    ///
    /// A run that learned nothing new writes nothing. The proposals are advice, never
    /// applied: the runtime does not edit the project or its checks on its own.
    pub(super) fn debrief(&mut self) -> Result<(), SupervisorError> {
        let checks: Vec<(u32, String, bool, u32)> = self
            .tasks
            .tasks(&self.run_id)?
            .into_iter()
            .map(|t| {
                (
                    t.id,
                    t.description,
                    t.status == TaskStatus::Verified,
                    t.attempts,
                )
            })
            .collect();
        let records: Vec<makingrest_memory::MemoryRecord> = self
            .state
            .feedback
            .keys()
            .filter_map(|id| self.memory.get(RecordId(*id)).ok())
            .collect();
        let input = DebriefInput {
            run_id: &self.run_id,
            goal: &self.contract.goal,
            scope: self.scope.clone(),
            checks: &checks,
            ledger: &self.state.ledger,
            feedback: &self.state.feedback,
            records: &records,
        };
        let mut debrief = makingrest_memory::analyse(&input);
        if debrief.is_empty() {
            return Ok(());
        }
        makingrest_memory::write_back(&mut *self.memory, &input, &mut debrief)?;
        let insights: Vec<Value> = debrief
            .insights
            .iter()
            .map(|i| json!({"kind": i.label(), "summary": i.summary()}))
            .collect();
        let proposals: Vec<Value> = debrief
            .proposals
            .iter()
            .map(|p| json!({"title": p.title, "reason": p.reason, "change": p.change}))
            .collect();
        self.event(
            EventKind::Memory,
            json!({
                "step": self.steps,
                "action": "debrief",
                "insights": insights,
                "proposals": proposals,
                "written": debrief.written,
            }),
        )?;
        Ok(())
    }
}
