//! Keeping the conversation within its limit: trimming, briefs, carried memory, and resets.

use super::*;

impl<'a> Supervisor<'a> {
    /// For a `read_file` that returns exactly what an earlier read in this conversation
    /// returned, a short note in place of the same text again. The earlier output must
    /// still be whole: nothing was trimmed or compacted since. Asked again right after
    /// the note, the read gets the whole text once more: one model read the same two
    /// files eight times running, each time told they were unchanged. From the
    /// `REREAD_NUDGE_AT`th unchanged read on, it gets only a firm note to move on, since
    /// another model then read one file twelve times, half of them in full.
    pub(super) fn unchanged_read(
        &mut self,
        step: u32,
        call: &ToolCall,
        result: &makingrest_tools::ToolResult,
    ) -> Option<String> {
        if call.name != "read_file" || !result.ok {
            return None;
        }
        let short = result.content.len() < UNCHANGED_READ_MIN;
        let key = call.arguments.trim().to_string();
        let hash = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            result.content.hash(&mut h);
            h.finish()
        };
        match self.reads.get(&key) {
            Some(&(seen, at, stubbed, repeats)) if seen == hash && at > self.trimmed_at => {
                let repeats = repeats + 1;
                if repeats >= REREAD_NUDGE_AT {
                    // However short the text, reading it over and over is a loop to break.
                    self.reads.insert(key, (hash, at, true, repeats));
                    Some(format!(
                        "[you have now read this {} times and it has not changed; its whole text is in your read at step {at}. Stop rereading it: use what it says and go on with the work]",
                        repeats + 1
                    ))
                } else if !stubbed && !short {
                    self.reads.insert(key, (hash, at, true, repeats));
                    Some(format!(
                        "[unchanged since you read it at step {at}: the content shown then is still current]"
                    ))
                } else {
                    self.reads.insert(key, (hash, step, false, repeats));
                    None
                }
            }
            _ => {
                self.reads.insert(key, (hash, step, false, 0));
                None
            }
        }
    }

    /// Trims old tool output once the conversation is past `TRIM_AT_SHARE` of the
    /// compaction limit, so a run reaches a full compaction later, or never.
    pub(super) fn trim_old_output(&mut self) -> Result<(), SupervisorError> {
        let limit = self.settings.compact_at_tokens;
        if limit == 0 {
            return Ok(());
        }
        let before = self.estimate_tokens();
        if (before as f64) < limit as f64 * TRIM_AT_SHARE {
            return Ok(());
        }
        // About four characters to a token, as `tokens` counts them.
        let min_chars = (limit as f64 * TRIM_MIN_SHARE * 4.0) as usize;
        let freed = trim_output(&mut self.messages, min_chars);
        if freed > 0 {
            self.trimmed_at = self.steps;
            // The provider's last count was for the longer conversation.
            self.reported_tokens = self.reported_tokens.saturating_sub(freed.div_ceil(4));
            let after = self.estimate_tokens();
            self.event(
                EventKind::Memory,
                json!({"step": self.steps, "action": "output_trimmed", "chars": freed, "tokens_before": before, "tokens_after": after}),
            )?;
        }
        Ok(())
    }

    /// A short brief that stands in for the conversation after a reset.
    fn brief(&self, header: &str, include_recent: bool) -> Result<String, SupervisorError> {
        let mut text = format!("{header}\n\n{}", self.goal_message()?);
        if !self.state.person_messages.is_empty() {
            text.push_str(
                "\n\nWhat the person told you during this run, oldest first. It still applies:",
            );
            for said in &self.state.person_messages {
                text.push_str(&format!("\n- {said}"));
            }
        }
        if !self.state.plan.is_empty() {
            text.push_str("\n\nYour plan so far:");
            for (index, step) in self.state.plan.iter().enumerate() {
                let status = serde_json::to_value(step.status)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default();
                text.push_str(&format!("\n{}. {} [{status}]", index + 1, step.title));
            }
        }
        let open: Vec<&Job> = self.state.jobs.iter().filter(|j| !j.collected).collect();
        if !open.is_empty() {
            text.push_str(&format!(
                "\n\nYour background jobs. Get the report and changes of each with {COLLECT_TOOL}:"
            ));
            for job in open {
                text.push_str(&format!("\n{}", self.job_text(job)));
            }
        }
        if !self.state.open_failures.is_empty() {
            text.push_str("\n\nStill failing, most recent last:");
            let open = &self.state.open_failures;
            let hidden = open.len().saturating_sub(BRIEF_FAILURES);
            if hidden > 0 {
                text.push_str(&format!(
                    "\n- ({hidden} older failures are not listed; they are in memory)"
                ));
            }
            for f in &open[hidden..] {
                text.push_str(&format!("\n- `{}` (memory #{})", f.key, f.record));
                if !f.attempts.is_empty() {
                    let skip = f.attempts.len().saturating_sub(BRIEF_ATTEMPTS);
                    let tried: Vec<&str> = f.attempts[skip..]
                        .iter()
                        .map(|a| a.description.as_str())
                        .collect();
                    let more = if skip > 0 {
                        format!(" ({skip} earlier not shown)")
                    } else {
                        String::new()
                    };
                    text.push_str(&format!(". Tried since{more}: {}", tried.join("; ")));
                }
            }
        }
        if !self.state.forbidden.is_empty() {
            text.push_str("\n\nApproaches the runtime will refuse:");
            for f in &self.state.forbidden {
                text.push_str(&format!("\n- {} (memory #{})", f.description, f.record));
            }
        }
        // The ledger knows more than the recent actions do: it knows which of them worked
        // and which were dead ends. A fresh context that is told both starts from the
        // useful part instead of rediscovering the rest.
        let criterion = self.current_criterion()?;
        let worked = self.state.ledger.worked_for(criterion);
        if !worked.is_empty() {
            text.push_str("\n\nWhat has worked on this check so far:");
            for entry in worked.iter().take(6) {
                text.push_str(&format!(
                    "\n- step {}: {} (worked {} of {} times)",
                    entry.last_step, entry.description, entry.effects, entry.tries
                ));
            }
        }
        let dead = self.state.ledger.dead_ends_for(criterion);
        if !dead.is_empty() {
            text.push_str("\n\nWhat has not worked on this check, do not repeat these:");
            for entry in dead.iter().take(10) {
                let tries = if entry.tries == 1 {
                    "1 try".to_string()
                } else {
                    format!("{} tries", entry.tries)
                };
                text.push_str(&format!(
                    "\n- step {}: {} ({tries}, none worked)",
                    entry.last_step, entry.description
                ));
            }
        }
        if include_recent && !self.state.recent.is_empty() {
            text.push_str("\n\nRecent actions, oldest first:");
            for a in &self.state.recent {
                let how = if a.ok { "ok" } else { "failed" };
                text.push_str(&format!("\n- step {}: {} ({how})", a.step, a.description));
            }
        }
        if let Some(reasoning) = last_reasoning(&self.messages) {
            text.push_str(&format!(
                "\n\nYour last reasoning before the reset:\n{reasoning}"
            ));
        }
        Ok(text)
    }

    /// Replaces the conversation with the system prompt and `texts`, logging the new
    /// messages so a resume rebuilds the same thing. Returns the new size in tokens.
    fn reset_conversation(
        &mut self,
        reason: &str,
        texts: Vec<String>,
        before: usize,
    ) -> Result<usize, SupervisorError> {
        let mut messages = vec![self.system.clone()];
        messages.extend(texts.iter().cloned().map(Message::user));
        let after = estimate_request(&messages, &self.specs);
        self.event(
            EventKind::Compaction,
            json!({
                "step": self.steps,
                "reason": reason,
                "before_tokens": before,
                "after_tokens": after,
                "limit_tokens": self.settings.compact_at_tokens,
                "messages": texts,
            }),
        )?;
        self.messages = messages;
        // Not the brief: it quotes the person, and game memory is never in it.
        self.runtime_messages = (2..self.messages.len()).collect();
        self.reported_tokens = 0;
        Ok(after)
    }

    /// What the last finish audit left open, and why. The goal message lists every
    /// requirement, those only the person can confirm included, but not the reasons.
    fn open_requirements(&self) -> Result<Vec<String>, SupervisorError> {
        let mut lines = Vec::new();
        for item in self.tasks.requirements(&self.run_id)? {
            let why = item.note.as_deref().map(str::trim).unwrap_or_default();
            if item.status == RequirementStatus::Open && !why.is_empty() && why != NEEDS_PERSON {
                lines.push(memory_glue::open_requirement(&item.requirement.text, why));
            }
        }
        for missing in &self.state.audit_missing {
            lines.push(memory_glue::open_requirement(
                missing,
                "asked for, and nothing shows it",
            ));
        }
        Ok(lines)
    }

    /// The carry block for a reset, within `max_tokens` and `CARRY_TOKENS`. It is
    /// counted against the run's memory total but not cut by the run cap, since the
    /// scratch notes must survive a reset. The game brief in it is rendered from the store
    /// as it is now. What it shows is logged and marked as shown.
    fn carry(
        &mut self,
        phase: InjectionPhase,
        max_tokens: usize,
    ) -> Result<Rendered, SupervisorError> {
        let brief = self.live_game_brief()?.map(|brief| brief.text);
        self.state.game_brief_key = self
            .state
            .game_id
            .as_deref()
            .filter(|_| brief.is_some())
            .map(|id| self.game_brief_key(id));
        self.state.game_brief = brief;
        let carried = self.live_carry(max_tokens)?;
        if carried.is_empty() {
            return Ok(carried);
        }
        let step = self.steps;
        self.state.budget.used += carried.tokens();
        self.state
            .shown
            .extend(carried.rows.iter().map(|(id, _)| (id.0, step)));
        self.note_injection(phase, &carried.text, &carried.rows)?;
        Ok(carried)
    }

    /// The carry block from the store and the run state as they are now, with
    /// `state.game_brief` as its brief.
    pub(super) fn live_carry(&self, max_tokens: usize) -> Result<Rendered, SupervisorError> {
        let requirements = self.open_requirements()?;
        let input = CarryInput {
            run_id: &self.run_id,
            game_id: self.state.game_id.as_deref(),
            target_hash: self.state.target_hash.as_deref(),
            requirements: &requirements,
            scratch: &self.state.capture.scratch,
            feedback: &self.state.feedback,
            in_card: &self.state.in_card,
            scope: &self.scope,
            platform: self.platform,
            game_brief: self.state.game_brief.as_deref(),
            profile: self.state.profile_note.as_deref(),
        };
        Ok(carry_block(
            &*self.memory,
            &input,
            max_tokens.min(CARRY_TOKENS),
        )?)
    }

    /// Rebuilds the project card from the store, not from the conversation, and puts it
    /// in the system message again. Logged only when its text changed, since an
    /// unchanged card costs nothing new.
    fn refresh_card(&mut self) -> Result<(), SupervisorError> {
        let card = self.memory.project_card(&self.scope, self.platform)?;
        let card = if card.tokens <= self.settings.memory.budgets.start {
            card
        } else {
            Card::default()
        };
        if card.text == self.card.text {
            return Ok(());
        }
        let prompt = self.prompt_with_card(&card);
        if !card.text.is_empty() {
            self.state.budget.used += card.tokens;
            self.note_injection(InjectionPhase::Compaction, &card.text, &card.rows)?;
        }
        self.system = Message::system(prompt);
        self.state.in_card = card.rows.iter().map(|(id, _)| id.0).collect();
        self.card = card;
        Ok(())
    }

    pub(super) fn fresh_context(&mut self, why: &str) -> Result<(), SupervisorError> {
        let before = self.estimate_tokens();
        let mut brief = self.brief(
            &format!("The runtime cleared the conversation because {why}. This brief replaces it. Take a fresh look rather than repeating earlier attempts."),
            false,
        )?;
        brief.push_str(&format!(
            "\n\nState now: working tree hash {}",
            tree_hash(&self.ctx.workdir)
        ));
        if let Some(desktop) = self.desktop.as_deref_mut() {
            match desktop.probe_hash() {
                Some(hash) => brief.push_str(&format!(
                    ", screen hash {hash}. Take a screenshot before acting on the screen."
                )),
                None => brief.push_str(". The approved window could not be captured just now."),
            }
        } else {
            brief.push('.');
        }
        let mut texts = vec![brief];
        // The reset drops what was shown, so nothing counts as recently shown now.
        self.state.shown.clear();
        self.reads.clear();
        self.state.briefed.clear();
        let budget = self.settings.memory.budgets.stuck;
        let carried = self.carry(InjectionPhase::Stuck, budget)?;
        let room = budget.saturating_sub(carried.tokens());
        if !carried.is_empty() {
            texts.push(carried.text);
        }
        let briefing = self.goal_briefing(room, BRIEF_RECORDS)?;
        if !briefing.is_empty() {
            self.note_injection(InjectionPhase::Stuck, &briefing.text, &briefing.rows)?;
            texts.push(briefing.text);
        }
        self.reset_conversation("fresh_context", texts, before)?;
        self.state.ladder.fresh_context_open = true;
        Ok(())
    }

    /// Compacts when the conversation reaches the token limit. Memory is written in the
    /// step that observes something, so nothing is buffered; the flush here consolidates
    /// memory and saves the run state before the transcript is dropped. The brief keeps
    /// the goal, the checks and their status, open failures with their memory ids, refused
    /// approaches, recent actions, the model's last reasoning, and a fresh memory briefing.
    ///
    /// Only an `Automatic` compaction waits for the size limit. One the person asked for
    /// does not count toward the thrash guard.
    pub(super) fn maybe_compact(
        &mut self,
        mode: CompactMode,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let limit = self.settings.compact_at_tokens;
        let before = self.estimate_tokens();
        if before < limit && mode == CompactMode::Automatic {
            return Ok(None);
        }
        let step = self.steps;
        self.state
            .compactions
            .retain(|s| step.saturating_sub(*s) < THRASH_WINDOW);
        let counts = mode != CompactMode::Requested;
        if counts && self.state.compactions.len() + 1 >= THRASH_LIMIT {
            return Ok(Some(Outcome::ContextExhausted {
                tokens: before,
                detail: format!(
                    "the conversation hit the compaction limit of {limit} tokens {THRASH_LIMIT} times within {THRASH_WINDOW} steps, so compacting again would not help. Raise compact_at or split the goal into smaller ones."
                ),
            }));
        }
        // The flush: everything the run has observed is already in the store or in the
        // run state, so this settles the candidates and saves before the transcript goes.
        // No model call. The summary below is never read back as memory.
        self.consolidate()?;
        self.curate_now("a compaction is coming")?;
        self.save()?;
        self.refresh_card()?;
        let mut texts = vec![self.brief(mode.header(), true)?];
        let mut notes = std::mem::take(&mut self.pending_notes);
        // The carry block has the game brief as it is now.
        notes.retain(|note| !is_game_brief(note));
        if !notes.is_empty() {
            texts.push(notes.join("\n\n"));
        }
        // The reset drops what was read and shown, so nothing counts as seen now.
        self.state.shown.clear();
        self.reads.clear();
        self.state.briefed.clear();
        let budget = self.settings.memory.budgets.compaction;
        let carried = self.carry(InjectionPhase::Compaction, budget)?;
        let room = budget.saturating_sub(carried.tokens());
        if !carried.is_empty() {
            texts.push(carried.text);
        }
        let briefing = self.goal_briefing(room, BRIEF_RECORDS)?;
        if !briefing.is_empty() {
            self.note_injection(InjectionPhase::Compaction, &briefing.text, &briefing.rows)?;
            texts.push(briefing.text);
        }
        let after = self.reset_conversation(mode.reason(), texts, before)?;
        if counts {
            self.state.compactions.push(step);
        }
        if after >= limit {
            return Ok(Some(Outcome::ContextExhausted {
                tokens: after,
                detail: format!(
                    "even the compacted brief is about {after} tokens, over the limit of {limit}. Raise compact_at or use a model with a larger context window."
                ),
            }));
        }
        // A kill before the next save must not lose what this reset showed.
        self.save()?;
        Ok(None)
    }
}
