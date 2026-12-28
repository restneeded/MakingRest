//! What a run draws from memory: its focus, files that change together, and fresh briefings.

use super::*;

impl<'a> Supervisor<'a> {
    /// What memory is about in this run: the goal, or for an executor its own task,
    /// without the project brief, team news, and plan the runtime added to it. Those are
    /// the same for every executor and would drown the task in retrieval and in notes.
    pub(super) fn memory_focus(&self) -> &str {
        if self.settings.executor_of.is_some() {
            bare_task(&self.contract.goal)
        } else {
            &self.contract.goal
        }
    }

    /// Keeps what a side by side merge showed: the files an executor had to change
    /// outside its area change together with its area. Recorded once per pair, so later
    /// plans keep them in one step.
    pub(super) fn remember_coupling(
        &mut self,
        owns: &[String],
        strays: &[String],
    ) -> Result<(), SupervisorError> {
        if owns.is_empty() || strays.is_empty() {
            return Ok(());
        }
        let context = format!("{COUPLED} {} | {}", owns.join(", "), strays.join(", "));
        if self
            .coupled_files()?
            .iter()
            .any(|(a, b)| a.join(", ") == owns.join(", ") && b.join(", ") == strays.join(", "))
        {
            return Ok(());
        }
        let body = RecordBody {
            kind: RecordKind::Fact,
            source: Source::Runtime,
            scope: self.scope.clone(),
            platforms: Vec::new(),
            fingerprint: None,
            context,
            error: None,
            note: format!(
                "Changing {} also needed changes to {}. Give them to the same plan step, or make one step need the other; do not split them across executors working at the same time.",
                owns.join(", "),
                strays.join(", ")
            ),
            attempted_fix: None,
            outcome: FixOutcome::Untried,
            evidence: vec![Evidence::Run(self.run_id.clone())],
            linked: Vec::new(),
            meta: RecordMeta::new(Origin::RuntimeFailure),
        };
        let id = self.memory.record(body)?;
        self.event(
            EventKind::Memory,
            json!({"step": self.steps, "action": "coupling_recorded", "record": id.0, "owns": owns, "also": strays}),
        )?;
        Ok(())
    }

    /// Files earlier runs found change together, from memory: pairs of path lists.
    fn coupled_files(&self) -> Result<CoupledPairs, SupervisorError> {
        let query = Query {
            text: COUPLED.to_string(),
            scope: Some(self.scope.clone()),
            kinds: vec![RecordKind::Fact],
            max_records: 50,
            max_tokens: 20_000,
            ..Query::default()
        };
        let split = |s: &str| -> Vec<String> {
            s.split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect()
        };
        Ok(self
            .memory
            .query(&query)?
            .into_iter()
            .filter_map(|r| {
                let rest = r.body.context.strip_prefix(COUPLED)?;
                let (a, b) = rest.split_once(" | ")?;
                Some((split(a), split(b)))
            })
            .collect())
    }

    /// Warnings for a plan that hands files known to change together to steps that would
    /// run at the same time.
    pub(super) fn coupling_warnings(&self, plan: &[delegate::PlanStep]) -> Vec<String> {
        let together = parallel::independent_steps(plan);
        if together.len() < 2 {
            return Vec::new();
        }
        let Ok(pairs) = self.coupled_files() else {
            return Vec::new();
        };
        let covers = |step: u32, paths: &[String]| -> bool {
            let owns: Vec<String> = plan[step as usize - 1]
                .owns
                .iter()
                .filter_map(|p| parallel::claim_key(p))
                .collect();
            paths
                .iter()
                .filter_map(|p| parallel::claim_key(p))
                .any(|k| owns.iter().any(|o| parallel::claims_overlap(o, &k)))
        };
        let mut out = Vec::new();
        for (a, b) in pairs {
            for &x in &together {
                for &y in &together {
                    if x != y && covers(x, &a) && covers(y, &b) {
                        out.push(format!(
                            "memory says {} and {} change together, but steps {x} and {y} would split them across executors working at the same time; put them in one step, or make one need the other",
                            a.join(", "),
                            b.join(", ")
                        ));
                    }
                }
            }
        }
        out
    }

    /// Whether the model followed a record often enough in this run to have learned it.
    fn learned(&self, id: RecordId) -> bool {
        self.state
            .feedback
            .get(&id.0)
            .is_some_and(|f| f.helped + f.misled >= LEARNED_AFTER)
    }

    /// Renders the records of a briefing the model does not already have: not on the
    /// card, not shown in the last few steps, and not learned in this run. Lines that
    /// forbid an approach skip the card and learned checks, not the repeat rule. What is rendered is counted against the
    /// run cap and marked as shown.
    pub(super) fn render_fresh(
        &mut self,
        briefing: &Briefing,
        heading: &str,
        max_tokens: usize,
        max_records: usize,
    ) -> Rendered {
        let step = self.steps;
        let fresh = Briefing {
            items: briefing
                .items
                .iter()
                .filter(|item| {
                    let id = item.record.id;
                    // A forbid line skips the card and learned checks, but not the repeat
                    // rule: the runtime refuses the forbidden action anyway, with the
                    // record named, so showing the line every step only costs tokens.
                    // Phase 7 found it shown three steps running in the config key
                    // scenario.
                    !self.recently_shown(id, step)
                        && !self.state.briefed.contains(&id.0)
                        && !restates_own_failure(&item.record.body, &self.run_id)
                        && (item.stance == Stance::ForbidsApproach
                            || !(self.state.in_card.contains(&id.0) || self.learned(id)))
                })
                .cloned()
                .collect(),
        };
        let rendered = self
            .state
            .budget
            .render(&fresh, heading, max_tokens, max_records);
        self.state
            .briefed
            .extend(rendered.rows.iter().map(|(id, _)| id.0));
        self.state
            .shown
            .retain(|(_, s)| step.saturating_sub(*s) < BRIEFING_REPEAT_STEPS);
        self.state
            .shown
            .extend(rendered.rows.iter().map(|(id, _)| (id.0, step)));
        rendered
    }

    /// Logs memory text that is about to reach the model: one row per record in the
    /// store's injection log and one `Memory` event with the cost of the whole text.
    pub(super) fn note_injection(
        &mut self,
        phase: InjectionPhase,
        text: &str,
        rows: &[(RecordId, usize)],
    ) -> Result<(), SupervisorError> {
        if text.is_empty() {
            return Ok(());
        }
        let step = self.steps;
        self.memory.log_injection(&self.run_id, step, phase, rows)?;
        self.event(EventKind::Memory, injected_event(step, phase, text, rows))?;
        Ok(())
    }
}
