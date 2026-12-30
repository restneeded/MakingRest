//! Memory tools and briefings: notes, searches, predictions, and early reads.

use super::*;

impl<'a> Supervisor<'a> {
    pub(super) fn note_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        let seq = self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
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
        let (ok, reply, data) = memory_note(&mut self.state.capture, &mut ctx, &args)?;
        if let Some(Value::Number(id)) = data.get("about")
            && let Some(id) = id.as_u64()
        {
            let helped = data["verdict"] == "helped";
            apply_feedback(&mut self.state.feedback, &[RecordId(id)], true, helped);
        }
        let candidate = data.get("candidate").cloned().unwrap_or(Value::Null);
        self.event(EventKind::Memory, data)?;
        self.answer(step, call, ok, &reply, json!({"candidate": candidate}))?;
        Ok(())
    }

    /// The failure an action is expected to produce, if it failed before: an open
    /// failure in this run, or the newest record in memory for the same action.
    pub(super) fn predicted_fingerprint(
        &self,
        description: &str,
    ) -> Result<Option<Fingerprint>, SupervisorError> {
        if let Some(open) = self
            .state
            .open_failures
            .iter()
            .find(|f| f.key == description)
        {
            return Ok(Some(Fingerprint::from_normalized(open.fingerprint.clone())));
        }
        Ok(self
            .memory
            .latest_failure_for_context(description, &self.scope, self.platform)?
            .and_then(|r| r.body.fingerprint))
    }

    /// The working folder's hash. Reading every file is the costly part of a step in a
    /// large project, so the last hash is used again while no tool that changes things
    /// has run since (the counter `checkmemo` keeps), for up to `TREE_KEPT`, after which
    /// changes a program in the background made are picked up.
    pub(super) fn workdir_tree(&mut self) -> String {
        let generation = crate::checkmemo::generation();
        if let Some((kept, at, hash)) = &self.tree_at
            && *kept == generation
            && at.elapsed() < TREE_KEPT
        {
            return hash.clone();
        }
        let hash = tree_hash(&self.ctx.workdir);
        self.tree_at = Some((generation, Instant::now(), hash.clone()));
        hash
    }

    /// Hash of what an action can change: the file for edits, the whole tree for shell
    /// commands. None for anything else.
    pub(super) fn probe(
        &mut self,
        name: &str,
        args: &Value,
        kind: Option<ActionKind>,
    ) -> Option<String> {
        match kind {
            Some(ActionKind::Edit) => {
                let path = resolve_in_workdir(&self.ctx.workdir, str_arg(args, "path")).ok()?;
                Some(file_hash(&path).unwrap_or_else(|| "missing".into()))
            }
            Some(ActionKind::Command) if name == "shell" => Some(self.workdir_tree()),
            Some(ActionKind::Desktop) => self.desktop.as_deref_mut()?.probe_call(name, args),
            _ => None,
        }
    }

    pub(super) fn recently_shown(&self, id: RecordId, step: u32) -> bool {
        self.state
            .shown
            .iter()
            .any(|(r, s)| *r == id.0 && step.saturating_sub(*s) < BRIEFING_REPEAT_STEPS)
    }

    /// Queues the parts of a briefing the model has not seen in the last few steps,
    /// within the step budget.
    pub(super) fn show_briefing(
        &mut self,
        briefing: &Briefing,
        heading: &str,
    ) -> Result<(), SupervisorError> {
        let step = self.steps;
        let budget = self.settings.memory.budgets.step;
        let rendered = self.render_fresh(briefing, heading, budget, STEP_RECORDS);
        if rendered.is_empty() {
            return Ok(());
        }
        let ids: Vec<u64> = rendered.rows.iter().map(|(id, _)| id.0).collect();
        self.event(
            EventKind::Memory,
            json!({"step": step, "action": "briefing", "records": ids, "about": heading}),
        )?;
        self.note_injection(InjectionPhase::Step, &rendered.text, &rendered.rows)?;
        self.pending_notes.push(rendered.text);
        Ok(())
    }

    /// Notes a path a tool touched. Returns true on the first touch of a path that has
    /// path scoped records in memory.
    pub(super) fn touch_path(&mut self, path: &str) -> Result<bool, SupervisorError> {
        let step = self.steps;
        if let Some(entry) = self.state.touched.iter_mut().find(|(p, _)| p == path) {
            entry.1 = step;
            return Ok(false);
        }
        self.state.touched.push((path.to_string(), step));
        if self.state.touched.len() > TOUCHED_MAX {
            self.state.touched.remove(0);
        }
        Ok(self.memory.has_path_records(&self.scope, path)?)
    }

    /// When the open criterion changes to a new one after the first check run, shows
    /// what memory knows about the new one.
    pub(super) fn criterion_changed(&mut self) -> Result<(), SupervisorError> {
        let current = self.current_criterion()?;
        if current == 0 || current == self.state.criterion {
            return Ok(());
        }
        let first = self.state.criterion == 0;
        self.state.criterion = current;
        if first {
            return Ok(());
        }
        let Some(task) = self
            .tasks
            .tasks(&self.run_id)?
            .into_iter()
            .find(|t| t.id == current)
        else {
            return Ok(());
        };
        let query = self.memory_query(task.description.clone(), None);
        let briefing = self.memory.briefing(&query)?;
        self.show_briefing(
            &briefing,
            &format!(
                "Memory briefing for the next check, `{}`:",
                flatten(&task.description, HEADING_CHARS)
            ),
        )
    }

    /// The `memory_search` tool: a few records that match the model's query, within the
    /// pull budget.
    pub(super) fn search_tool(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let text = args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if text.trim().is_empty() {
            self.answer(
                step,
                call,
                false,
                "memory_search needs a query: a few words about what to look for.",
                json!({}),
            )?;
            return Ok(());
        }
        // Game facts and crashes first when the run has a game or target. The search covers
        // every current module of the game; the active target only breaks ties.
        let mut target_text = String::new();
        let mut target_lines_count = 0usize;
        if self.state.game_id.is_some() || self.state.target_hash.is_some() {
            let lines = {
                let memory = TargetMemory::new(&*self.memory, self.binary_db_path().as_deref());
                memory.search_targets(
                    &text,
                    self.state.game_id.as_deref(),
                    self.state.target_hash.as_deref(),
                    PULL_RECORDS,
                )
            };
            // Notes can still answer when target facts can not be read, but not finding
            // any must not look like there are none.
            let lines = lines.unwrap_or_else(|error| {
                let error = flatten(&error.to_string(), HEADING_CHARS);
                vec![format!("target facts could not be read: {error}")]
            });
            for line in lines {
                let add = if target_text.is_empty() {
                    format!("Memory search results:\n- {line}")
                } else {
                    format!("\n- {line}")
                };
                if makingrest_memory::estimate_tokens(&target_text)
                    + makingrest_memory::estimate_tokens(&add)
                    > PULL_TOKENS
                {
                    break;
                }
                target_text.push_str(&add);
                target_lines_count += 1;
            }
        }
        let target_tokens = makingrest_memory::estimate_tokens(&target_text);
        let kinds = args
            .get("kind")
            .and_then(Value::as_str)
            .and_then(RecordKind::parse)
            .into_iter()
            .collect();
        let query = Query {
            kinds,
            max_records: PULL_RECORDS,
            max_tokens: PULL_TOKENS,
            ..self.memory_query(text, None)
        };
        let items = self
            .memory
            .retrieve(&query)?
            .into_iter()
            .map(|scored| BriefingItem {
                stance: stance_for(&scored.record),
                exact: scored.exact,
                record: scored.record,
            })
            .collect();
        let remaining = PULL_TOKENS.saturating_sub(target_tokens);
        let heading = if target_text.is_empty() {
            "Memory search results:"
        } else {
            "Related memory notes:"
        };
        let rendered = if remaining > 4 {
            self.state
                .budget
                .render(&Briefing { items }, heading, remaining, PULL_RECORDS)
        } else {
            Rendered::default()
        };
        let ids: Vec<u64> = rendered.rows.iter().map(|(id, _)| id.0).collect();
        let mut combined = target_text;
        if !rendered.text.is_empty() {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(&rendered.text);
        }
        if !combined.is_empty() {
            self.state.budget.used += target_tokens;
            self.state
                .shown
                .extend(rendered.rows.iter().map(|(id, _)| (id.0, step)));
            if !rendered.rows.is_empty() {
                self.memory.log_injection(
                    &self.run_id,
                    step,
                    InjectionPhase::Pull,
                    &rendered.rows,
                )?;
            }
            self.event(
                EventKind::Memory,
                json!({
                    "step": step,
                    "action": "injected",
                    "phase": "pull",
                    "records": ids,
                    "tokens": makingrest_memory::estimate_tokens(&combined),
                    "target_facts": target_lines_count,
                }),
            )?;
        }
        let reply = if combined.is_empty() {
            "Memory has nothing that matches.".to_string()
        } else {
            combined
        };
        self.answer(step, call, true, &reply, json!({"records": ids}))?;
        Ok(())
    }

    /// Compares what happened with a briefing's predictions and updates the records.
    /// Returns the records it judged.
    ///
    /// `fixed_since` says the action failed earlier in this run and files changed since
    /// then. A pass in that case is explained by the change, which fix linking records,
    /// so it does not count against the records that predicted the failure. Only a pass
    /// with nothing changed in between contradicts them.
    pub(super) fn cross_check(
        &mut self,
        briefing: &Briefing,
        succeeded: bool,
        had_effect: bool,
        observed: Option<Fingerprint>,
        seq: u64,
        fixed_since: bool,
    ) -> Result<Vec<RecordId>, SupervisorError> {
        let mut briefing = briefing.clone();
        if succeeded && fixed_since {
            briefing.items.retain(|item| {
                !matches!(
                    item.stance,
                    Stance::WarnsOfFailure | Stance::ForbidsApproach
                )
            });
        }
        if briefing.is_empty() {
            return Ok(Vec::new());
        }
        let outcome = ObservedOutcome {
            succeeded,
            had_effect,
            fingerprint: observed,
            evidence: self.run_evidence(seq),
        };
        let results = self.memory.after_action(&briefing, &outcome)?;
        let judged: Vec<_> = results
            .iter()
            .filter(|r| r.outcome != PredictionOutcome::Inconclusive)
            .collect();
        if !judged.is_empty() {
            let shown: Vec<Value> = judged
                .iter()
                .map(|r| {
                    json!({
                        "record": r.record.0,
                        "outcome": r.outcome.as_str(),
                        "status": r.status_after.as_str(),
                    })
                })
                .collect();
            self.event(
                EventKind::Memory,
                json!({"step": self.steps, "action": "cross_check", "results": shown}),
            )?;
        }
        Ok(judged.iter().map(|r| r.record).collect())
    }

    /// True when `key` failed earlier in this run and something changed since.
    pub(super) fn fixed_since(&self, key: &str) -> bool {
        self.state
            .open_failures
            .iter()
            .any(|f| f.key == key && !f.attempts.is_empty())
    }

    /// Cross checks the briefing from the Consult rung once the action it was about runs.
    pub(super) fn settle_consult(
        &mut self,
        key: &str,
        succeeded: bool,
        observed: Option<Fingerprint>,
        seq: u64,
    ) -> Result<Vec<RecordId>, SupervisorError> {
        if self.consult.as_ref().is_none_or(|(k, _)| k != key) {
            return Ok(Vec::new());
        }
        let Some((_, briefing)) = self.consult.take() else {
            return Ok(Vec::new());
        };
        let fixed_since = self.fixed_since(key);
        self.cross_check(&briefing, succeeded, true, observed, seq, fixed_since)
    }

    /// Runs the calls at the start of a reply that only read (files, git, the web) at
    /// the same time, so a model that asks for several at once waits for the slowest
    /// rather than for all of them in turn. Their results are handed out in order as the
    /// calls are handled, with every check and record as before. Only the calls before
    /// the first one that may change something are run early, so none of them reads
    /// what an earlier call in the reply was meant to change.
    pub(super) fn prefetch(&mut self, calls: &[ToolCall]) {
        self.prefetched.clear();
        let reads: Vec<&ToolCall> = calls
            .iter()
            .take_while(|c| {
                PREFETCH_TOOLS.contains(&c.name.as_str())
                    && self.specs.iter().any(|s| s.name == c.name)
                    && !self.desktop.as_deref().is_some_and(|d| d.handles(&c.name))
            })
            .collect();
        if reads.len() < 2 {
            return;
        }
        let mut call_ctx = self.ctx.clone();
        call_ctx.game_id = self.state.game_id.clone();
        let (tools, ctx) = (self.tools, &call_ctx);
        let results: Vec<(String, makingrest_tools::ToolResult)> = std::thread::scope(|scope| {
            let running: Vec<_> = reads
                .iter()
                .map(|call| {
                    scope.spawn(move || {
                        (
                            call.id.clone(),
                            tools.call(ctx, &call.name, &call.arguments),
                        )
                    })
                })
                .collect();
            running.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        self.prefetched.extend(results);
    }
}
