//! The active game and target of a run, its tool profile, and the game brief shown for them.

use super::*;

/// How the line of the profile note that names the game's preferred route starts.
const ROUTE_NOTE: &str = "Preferred route for ";
/// Most characters of the game's name and of the reason in that line, so that it fits the
/// share a reset keeps for the profile note.
const ROUTE_GAME_CHARS: usize = 40;
const ROUTE_REASON_CHARS: usize = 100;

impl<'a> Supervisor<'a> {
    /// The workbench mode of this run, such as external, internal, or dma.
    pub(super) fn workbench_mode(&self) -> Option<String> {
        self.settings
            .workbench
            .as_ref()
            .map(|w| w.mode.as_str().to_string())
    }

    /// Where binary.db lives for the target memory read model.
    pub(super) fn binary_db_path(&self) -> Option<PathBuf> {
        self.settings.binary_db.clone().or_else(|| {
            self.memory
                .path()
                .and_then(|p| p.parent().map(|dir| dir.join("binary.db")))
        })
    }

    /// Reads the run's session.json binary, if the workbench wrote one.
    pub(super) fn session_target(&self) -> Option<ReTarget> {
        let dir = self.settings.workbench.as_ref()?.workbench_dir.clone()?;
        let path = dir.join("session.json");
        let session = makingrest_wbcore::WorkbenchSession::load(&path)
            .ok()
            .flatten()?;
        let binary = session.binary?;
        if binary.sha256.trim().is_empty() {
            return None;
        }
        if let Ok(Some(existing)) = self.memory.re_target(&binary.sha256) {
            return Some(existing);
        }
        let lower = binary.path.to_ascii_lowercase();
        let kind = if lower.ends_with(".exe") || lower.ends_with(".dll") {
            "pe"
        } else if lower.ends_with(".so") {
            "elf"
        } else {
            "binary"
        };
        Some(ReTarget {
            hash: binary.sha256,
            path: binary.path,
            kind: kind.into(),
            arch: binary.arch,
            size: binary.size,
        })
    }

    /// Establishes the active game and target from what this run probed or its workbench
    /// session recorded. Never guesses from the working folder.
    pub(super) fn update_active_target(&mut self) -> Result<(), SupervisorError> {
        self.update_active_target_since(self.state.game_id.clone(), self.state.target_hash.clone())
    }

    /// `update_active_target` for a profile that was made for `game` and `target`. A resume
    /// may have chosen another game since.
    pub(super) fn update_active_target_since(
        &mut self,
        game: Option<String>,
        target: Option<String>,
    ) -> Result<(), SupervisorError> {
        let mut targets = Vec::new();
        if let Some(target) = self.memory.re_latest_target_for_run(&self.run_id)? {
            targets.push(target);
        }
        if let Some(target) = self.session_target()
            && !targets.iter().any(|t| t.hash == target.hash)
        {
            targets.push(target);
        }
        let game_disabled = self.settings.game_id.as_deref() == Some("none");
        // Whether the active target belongs to the active game, which stays when a target
        // of no game becomes active.
        let mut tracked = false;
        for target in targets {
            let link = self
                .memory
                .re_upsert_target_linked(&target, Some(&self.run_id))?;
            if game_disabled {
                continue;
            }
            let game_id = link.game_id.or_else(|| {
                self.memory
                    .game_for_target(&target.hash)
                    .ok()
                    .flatten()
                    .map(|g| g.id)
            });
            let name = game_id
                .as_deref()
                .and_then(|id| self.memory.game_profile(id).ok().flatten())
                .map(|g| g.name);
            tracked = game_id.is_some();
            if let Some(game_id) = game_id {
                self.carry_signatures(&game_id, &target)?;
                if self.state.game_id.as_deref() != Some(game_id.as_str())
                    || self.state.target_hash.as_deref() != Some(target.hash.as_str())
                {
                    self.state.game_id = Some(game_id);
                    self.state.game_name = name;
                    self.state.target_hash = Some(target.hash);
                }
            } else if self.state.target_hash.as_deref() != Some(target.hash.as_str()) {
                self.state.target_hash = Some(target.hash);
            }
        }
        self.state.bind_visual_target();
        // Finding the first game or target of a run is not a change of it, and neither is
        // another file of the same game: the engine is the game's.
        let same_game = tracked && game.is_some() && self.state.game_id == game;
        let moved = (game.is_some() && self.state.game_id != game)
            || (!same_game
                && target.is_some()
                && self.state.target_hash.is_some()
                && self.state.target_hash != target);
        self.refresh_profile(!moved)
    }

    /// Brings the signatures of the version of a linked target before it, and the visual
    /// roles they locate, to that target. Tried once a session, whoever linked it: the
    /// router may have done so already. A failure is logged and the next session tries again.
    fn carry_signatures(
        &mut self,
        game_id: &str,
        target: &ReTarget,
    ) -> Result<(), SupervisorError> {
        if !self.carried_to.insert(target.hash.clone()) {
            return Ok(());
        }
        // Without a store there is nothing to carry, and looking must not make one.
        let Some(db) = self.binary_db_path().filter(|path| path.is_file()) else {
            return Ok(());
        };
        let targets = self.memory.game_targets(game_id)?;
        let Some(linked) = targets.iter().find(|t| t.target_hash == target.hash) else {
            return Ok(());
        };
        let older: Vec<String> = targets
            .iter()
            .filter(|t| {
                t.target_hash != linked.target_hash
                    && t.module == linked.module
                    && t.arch == linked.arch
                    && t.first_seen <= linked.first_seen
            })
            .map(|t| t.target_hash.clone())
            .collect();
        let source = makingrest_wbcore::Source::new(
            "makingrest",
            env!("CARGO_PKG_VERSION"),
            makingrest_wbcore::source::Provenance::Derived,
        );
        let path = self.ctx.workdir.join(&target.path);
        let carried = makingrest_bindb::BinaryDb::open(&db).and_then(|mut db| {
            makingrest_static::relocate_signatures(&mut db, &path, &target.hash, &older, &source)
        });
        let mut data = match carried {
            Ok(None) => return Ok(()),
            Ok(Some(report)) => json!({
                "action": "signatures_carried",
                "from": report.from,
                "carried": report.carried.len(),
                "visual_roles": report.visual_roles,
                "ambiguous": report.ambiguous,
                "missing": report.missing,
            }),
            Err(error) => json!({
                "action": "signature_carry_failed",
                "code": error.code,
                "error": error.message,
            }),
        };
        data["step"] = json!(self.steps);
        data["game_id"] = json!(game_id);
        data["target_hash"] = json!(target.hash);
        self.event(EventKind::Memory, data)?;
        Ok(())
    }

    /// Recomputes the tool profile from the game profile, workbench session, and probed
    /// target. When none of them knows the engine and `keep_engine` is set, the engine the
    /// profile already has stays, such as one the goal declared. A native PE target does not
    /// tell: Unity and Unreal games ship as plain native files too. When the
    /// profile changes, injects a short deterministic note and logs a profile event; the
    /// system message is not rewritten, keeping the prompt cache stable. The game's preferred
    /// route is a line of the same note and never an input of the profile. It is shown when
    /// it is new or changed, also when the profile is not.
    fn refresh_profile(&mut self, keep_engine: bool) -> Result<(), SupervisorError> {
        use makingrest_wbcore::{EngineFamily, TargetKindHint};
        let Some(wb) = self.settings.workbench.as_ref() else {
            return Ok(());
        };
        if !wb.enabled {
            return Ok(());
        }
        let visual_goal = self.visual_goal();
        let mut inputs = profile_inputs(
            self.memory,
            wb.mode,
            self.state.game_id.as_deref(),
            wb.menu_template.is_some(),
            visual_goal,
            self.settings
                .desktop
                .as_ref()
                .is_some_and(|d| d.scope.allow_control),
        );
        // A game marked as unknown says no more than one without an engine.
        inputs.engine = inputs.engine.filter(|e| *e != EngineFamily::Unknown);
        if let Some(dir) = wb.workbench_dir.as_deref()
            && let Ok(Some(session)) =
                makingrest_wbcore::WorkbenchSession::load(&dir.join("session.json"))
        {
            if inputs.engine.is_none() && session.engine.value != EngineFamily::Unknown {
                inputs.engine = Some(session.engine.value.clone());
            }
            if inputs.anti_cheat.is_none()
                && session.anti_cheat.value != makingrest_wbcore::AntiCheatClass::Unknown
            {
                inputs.anti_cheat = Some(session.anti_cheat.value);
            }
        }
        if let Ok(Some(target)) = self.memory.re_latest_target_for_run(&self.run_id) {
            inputs.target_kind = TargetKindHint::parse(&target.kind);
        }
        if keep_engine
            && inputs.engine.is_none()
            && matches!(
                inputs.target_kind.unwrap_or_default(),
                TargetKindHint::Unknown | TargetKindHint::NativePe
            )
        {
            inputs.engine = self.state.tool_profile.as_ref().map(|p| p.engine.clone());
        }
        let profile = makingrest_wbcore::resolve(&inputs);
        let key = profile_key(&profile);
        let same_profile = self.state.tool_profile.as_ref() == Some(&profile)
            && self.state.tool_profile_key.as_deref() == Some(key.as_str());
        let route = self.route_note()?;
        let kept = self.state.profile_note.as_deref().unwrap_or_default();
        let (kept_route, kept_profile): (Vec<&str>, Vec<&str>) =
            kept.lines().partition(|line| line.starts_with(ROUTE_NOTE));
        let same_route = kept_route.first().copied() == route.as_deref();
        if same_profile && same_route {
            return Ok(());
        }
        let update = if same_profile {
            kept_profile.join("\n")
        } else {
            makingrest_wbcore::update_note(&profile)
        };
        // The route goes first, so a reset short of room keeps it.
        let join = |route: Option<&str>, update: &str| {
            let parts = route.into_iter().chain(Some(update));
            let parts: Vec<&str> = parts.filter(|part| !part.is_empty()).collect();
            parts.join("\n")
        };
        let whole = join(route.as_deref(), &update);
        let note = join(
            route.as_deref().filter(|_| !same_route),
            if same_profile { "" } else { &update },
        );
        self.state.tool_profile = Some(profile.clone());
        self.state.tool_profile_key = Some(key);
        self.state.profile_note = (!whole.is_empty()).then_some(whole);
        if same_profile && note.is_empty() {
            // The route is gone, which leaves nothing to say.
            return Ok(());
        }
        let step = self.steps;
        let tokens = makingrest_memory::estimate_tokens(&note);
        self.memory
            .log_injection(&self.run_id, step, InjectionPhase::Profile, &[])?;
        let mut data = profile_event(&profile);
        data["step"] = json!(step);
        data["action"] = json!("profile");
        data["phase"] = json!("profile");
        data["tokens"] = json!(tokens);
        data["note"] = json!(note);
        self.event(EventKind::Memory, data)?;
        if !note.is_empty() {
            self.pending_notes.push(note);
        }
        Ok(())
    }

    /// The line that tells the model which route earlier work chose for the active game.
    fn route_note(&self) -> Result<Option<String>, SupervisorError> {
        let Some(game_id) = self.state.game_id.as_deref() else {
            return Ok(None);
        };
        let Some(preferred) = self.memory.route_for_game(game_id)? else {
            return Ok(None);
        };
        let game = self
            .memory
            .game_profile(game_id)?
            .map_or_else(|| "this game".to_string(), |game| game.name);
        let why = preferred
            .reason
            .map(|reason| format!(" ({})", clip_line(&reason, ROUTE_REASON_CHARS)))
            .unwrap_or_default();
        Ok(Some(format!(
            "{ROUTE_NOTE}{}: {}{why}. Guidance only: the mode, engine, target, and newer attempts come first.",
            clip_line(&game, ROUTE_GAME_CHARS),
            preferred.route,
        )))
    }

    /// Picks up a change of the active game or target and shows the game brief for it with
    /// the next request. A brief for the one before is taken out of the conversation, since
    /// its offsets are for another game, or put another module first.
    pub(super) fn follow_target(&mut self) -> Result<(), SupervisorError> {
        self.update_active_target()?;
        self.reuse_artifacts()?;
        let key = self
            .state
            .game_id
            .as_deref()
            .map(|id| self.game_brief_key(id));
        if self.state.game_brief.is_some() && self.state.game_brief_key != key {
            return self.refresh_game_memory();
        }
        self.maybe_inject_game_brief(GAME_BRIEF_TOKENS)?;
        Ok(())
    }

    /// Renders and injects the first game brief of a run, or the first one that could be
    /// rendered. Returns it, or None when one was shown or there is no game.
    pub(super) fn maybe_inject_game_brief(
        &mut self,
        budget: usize,
    ) -> Result<Option<GameBrief>, SupervisorError> {
        let Some(game_id) = self.state.game_id.clone() else {
            return Ok(None);
        };
        if budget == 0 {
            return Ok(None);
        }
        let key = self.game_brief_key(&game_id);
        if self.state.game_brief_key.as_deref() == Some(key.as_str()) {
            return Ok(None);
        }
        let full = match self.render_game_brief(&game_id, GAME_BRIEF_TOKENS) {
            Ok(full) => full,
            Err(error) => {
                // Such as a corrupt binary.db. Remembered, so it is reported once.
                self.state.game_brief_key = Some(key);
                self.game_brief_failed(&game_id, &error)?;
                return Ok(None);
            }
        };
        let full_text = full.text.clone();
        // Each render reads the whole game from both databases, so the full brief is only
        // rendered again, shorter, when it does not fit.
        let brief = if full.tokens <= budget {
            full
        } else {
            self.render_game_brief(&game_id, budget)?
        };
        self.log_game_brief(&brief)?;
        self.state.game_brief = Some(full_text);
        self.state.game_brief_key = Some(key);
        if !brief.text.is_empty() {
            self.pending_notes.push(brief.text.clone());
        }
        Ok(Some(brief))
    }

    pub(super) fn game_brief_key(&self, game_id: &str) -> String {
        format!(
            "{game_id}:{}",
            self.state.target_hash.as_deref().unwrap_or("")
        )
    }

    /// Whether a check of the goal looks at what is drawn.
    fn visual_goal(&self) -> bool {
        self.contract
            .criteria
            .iter()
            .any(|c| matches!(c.verifier, Verifier::Visual { .. }))
    }

    /// For a visual goal, the line that says whether the active target has all the data an
    /// overlay reads, or which roles it lacks. None when that cannot be told.
    fn visual_line(&self) -> Option<String> {
        use makingrest_bindb::{BinaryDb, Feature};
        if !self.visual_goal() {
            return None;
        }
        let hash = self.state.target_hash.as_deref()?;
        let db = BinaryDb::open_read_only(&self.binary_db_path()?).ok()??;
        let status = db.visual_status(hash, Feature::Overlay).ok()?;
        // A recipe with roles of a later feature is judged for that one as a whole, so only
        // what the overlay itself lacks counts here.
        let overlay = status
            .features
            .iter()
            .find(|f| f.feature == Feature::Overlay)?;
        let (missing, invalid): (Vec<&str>, Vec<&str>) = overlay
            .lacks
            .iter()
            .copied()
            .partition(|role| status.missing.contains(role));
        let mut line = format!(
            "{}{} for {}",
            memory_glue::VISUAL_DATA,
            overlay.status,
            overlay.feature
        );
        for (what, roles) in [("missing", missing), ("invalid", invalid)] {
            if !roles.is_empty() {
                line.push_str(&format!("; {what} {}", roles.join(", ")));
            }
        }
        Some(line)
    }

    /// The game brief as the store has it now, with the visual line last. That line is kept
    /// within `budget` before the facts are, unless it would take more than half of it.
    fn render_game_brief(&self, game_id: &str, budget: usize) -> Result<GameBrief, MemoryError> {
        #[cfg(test)]
        tests::BRIEF_RENDERS.with(|n| n.set(n.get() + 1));
        let visual = self
            .visual_line()
            .map(|line| format!("\n{line}"))
            .filter(|line| makingrest_memory::estimate_tokens(line) <= budget / 2);
        let reserved = visual
            .as_deref()
            .map_or(0, makingrest_memory::estimate_tokens);
        let memory = TargetMemory::new(&*self.memory, self.binary_db_path().as_deref());
        let mut brief = memory.game_brief(
            game_id,
            self.state.target_hash.as_deref(),
            Some(self.memory_focus()),
            self.workbench_mode().as_deref(),
            budget - reserved,
        )?;
        if let Some(line) = visual.filter(|_| !brief.text.is_empty()) {
            brief.text.push_str(&line);
            brief.tokens = makingrest_memory::estimate_tokens(&brief.text);
            brief.limit = budget;
        }
        Ok(brief)
    }

    /// The game brief for a reset, a resume, or a new target, from the store and never from
    /// an earlier copy. When it can not be rendered the run goes on without one: an old copy may
    /// state facts that no longer hold.
    pub(super) fn live_game_brief(&mut self) -> Result<Option<GameBrief>, SupervisorError> {
        let Some(game_id) = self.state.game_id.clone() else {
            return Ok(None);
        };
        match self.render_game_brief(&game_id, GAME_BRIEF_TOKENS) {
            Ok(brief) => Ok(Some(brief)),
            Err(error) => {
                self.game_brief_failed(&game_id, &error)?;
                Ok(None)
            }
        }
    }

    /// Logs that the game brief could not be rendered. The run goes on without it.
    fn game_brief_failed(
        &mut self,
        game_id: &str,
        error: &MemoryError,
    ) -> Result<(), SupervisorError> {
        self.event(
            EventKind::Memory,
            json!({"step": self.steps, "action": "game_brief_failed", "game_id": game_id, "error": error.to_string()}),
        )?;
        Ok(())
    }

    /// Makes the game memory in the conversation what the store has now, for the game and
    /// target active now: on a resume, and when either of those changed. Old game briefs
    /// are taken out of the runtime's messages, whichever session, target, or reset they
    /// are from, and the block a reset carried over is built again. The current brief is
    /// then shown, unless a copy of it is still there. Every other message stays as it was,
    /// replies with their reasoning included, and so does the log. A provider that ties
    /// reasoning to what came before it and refuses the request gets it again without
    /// reasoning, as after a trim (see `trim_output`).
    pub(super) fn refresh_game_memory(&mut self) -> Result<(), SupervisorError> {
        // One of a target that was active for part of a step has not been sent yet.
        self.pending_notes.retain(|note| !is_game_brief(note));
        let live = self.live_game_brief()?.filter(|b| !b.text.is_empty());
        let current = live.as_ref().map(|brief| brief.text.clone());
        let shown = std::mem::replace(&mut self.state.game_brief, current.clone());
        // Kept when it could not be rendered too, so that is reported once.
        self.state.game_brief_key = self
            .state
            .game_id
            .as_deref()
            .map(|id| self.game_brief_key(id));
        let mut in_view = false;
        let budgets = self.settings.memory.budgets;
        let carried = self.live_carry(budgets.compaction.max(budgets.stuck))?;

        let mut dropped = 0;
        let mut carry_rebuilt = false;
        // Newest first, so of several current copies the last one stays.
        for &index in self.runtime_messages.iter().rev() {
            let Some(ContentPart::Text(text)) = self.messages[index].content.first_mut() else {
                continue;
            };
            if text.starts_with(CARRY_HEADER) {
                in_view |= shown == current;
                let now = if carried.is_empty() {
                    CARRY_HEADER_EMPTY
                } else {
                    carried.text.as_str()
                };
                if text != now {
                    *text = now.to_string();
                    carry_rebuilt = true;
                }
                continue;
            }
            let keep = current.as_deref().filter(|_| !in_view);
            let (gone, stayed) = drop_game_briefs(text, keep);
            dropped += gone;
            in_view |= stayed;
        }
        if dropped > 0 || carry_rebuilt {
            self.event(
                EventKind::Memory,
                json!({"step": self.steps, "action": "game_brief_refreshed", "dropped": dropped, "carry_rebuilt": carry_rebuilt}),
            )?;
        }
        match live {
            Some(brief) if !in_view && shown.is_none() => {
                self.log_game_brief(&brief)?;
                self.pending_notes.push(brief.text);
                Ok(())
            }
            Some(brief) if !in_view => self.show_game_brief_again(brief),
            _ => Ok(()),
        }
    }

    /// Shows the current game brief in place of the copies that were taken out.
    fn show_game_brief_again(&mut self, brief: GameBrief) -> Result<(), SupervisorError> {
        let mut note =
            format!("{GAME_BRIEF_AGAIN} It takes the place of what this run was shown before.");
        if let Some(refuted) =
            memory_glue::refuted_line(&*self.memory, &self.run_id, self.state.game_id.as_deref())?
        {
            note.push_str(&format!("\n{refuted}"));
        }
        note.push_str(&format!("\n{}", brief.text));
        self.log_game_brief(&brief)?;
        self.pending_notes.push(note);
        Ok(())
    }

    /// Logs a game brief on its way to the model and counts its tokens.
    fn log_game_brief(&mut self, brief: &GameBrief) -> Result<(), SupervisorError> {
        let step = self.steps;
        let rows: Vec<(RecordId, usize)> = brief
            .record_ids
            .iter()
            .map(|id| (RecordId(*id), 0))
            .collect();
        if !rows.is_empty() {
            self.memory
                .log_injection(&self.run_id, step, InjectionPhase::Game, &rows)?;
        }
        self.event(
            EventKind::Memory,
            json!({
                "step": step,
                "action": "injected",
                "phase": "game",
                "game": brief.game,
                "game_id": brief.game_id,
                "target_hash": brief.target_hash,
                "tokens": brief.tokens,
                "records": brief.record_ids,
                "facts": brief.facts_included,
                "facts_omitted": brief.facts_omitted,
                "stale": brief.stale_included,
                "crashes": brief.crashes_included,
                "notes": brief.records_included,
            }),
        )?;
        self.state.budget.used += brief.tokens;
        Ok(())
    }
}
