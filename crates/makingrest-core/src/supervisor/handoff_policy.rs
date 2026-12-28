//! What a handoff must have before it goes out: refusals, filled-in fields, and briefings.

use super::*;

impl<'a> Supervisor<'a> {
    /// A handoff that is nearly the same task as one that failed in this run is refused
    /// once with what happened then, so the planner changes something before trying again.
    /// When the retry that warning let through failed too, it is refused every time. One
    /// such task holds back all of `asks`, so the planner sends a whole batch again.
    ///
    /// A task an earlier executor declined does not count once the person has changed to
    /// one that is not guarded: that is no failure of the task, and the new one never saw it.
    pub(super) fn repeats_a_failure(&mut self, asks: &[delegate::DelegateArgs]) -> Option<String> {
        let unguarded = self
            .own_executor
            .as_deref()
            .or(self.executor.as_deref())
            .is_some_and(|e| !e.capabilities().guarded);
        let current = &self.settings.executor_spec;
        let runs: Vec<Delegation> = self
            .state
            .delegations
            .iter()
            .filter(|d| !(unguarded && d.declined && d.executor != *current))
            .cloned()
            .collect();
        let runs = &runs;
        let mut warned = Vec::new();
        let mut problems = Vec::new();
        for (i, ask) in asks.iter().enumerate() {
            let this = (ask.task.as_str(), ask.owns.as_slice());
            let problem = match repeated_failure(runs, &self.state.repeats_refused, this.0, this.1)
            {
                Some(repeat) => {
                    let (number, steps) = (repeat.last.number, repeat.last.steps);
                    let outcome = repeat.last.outcome.as_deref().unwrap_or_default();
                    if repeat.last.declined {
                        if repeat.retried {
                            format!(
                                "the executor's model declined nearly the same task, last as executor run {number}, after it was sent once more. An equivalent task is not handed out again, though a genuinely narrower mechanical piece may still go out. Go on with the work that does not depend on it, and say when you finish that it was declined."
                            )
                        } else {
                            warned.push(number);
                            format!(
                                "the executor's model declined nearly the same task as executor run {number}. Rewrite or split it once around the stated objection into a narrow mechanical handoff with exact files and checks, correcting any wrong briefing or missing fact: it goes through once more, and not again if that fails too. Otherwise leave it, and say when you finish that it was declined."
                            )
                        }
                    } else if repeat.retried {
                        format!(
                            "nearly the same task has already failed {} times, last as executor run {number}, which ended {outcome} after {steps} steps. It is not handed out again, reworded or not. Read that report and hand out something different: a smaller piece, or another approach.",
                            repeat.failures
                        )
                    } else {
                        warned.push(number);
                        format!(
                            "executor run {number} was given nearly the same task and ended {outcome} after {steps} steps. Change something first: a smaller piece, another approach, or what it needs to know from that report. Sent again as it is, it goes through once more, and not again if that fails too."
                        )
                    }
                }
                None => {
                    // The one retry of a failed task, twice in the same batch.
                    let twin = asks[..i]
                        .iter()
                        .position(|a| same_handoff((&a.task, &a.owns), this));
                    let failed = || {
                        runs.iter()
                            .any(|d| handoff_failed(d) && same_handoff((&d.task, &d.owns), this))
                    };
                    match twin {
                        Some(twin) if failed() => format!(
                            "it is nearly the same as task {}, and a task that failed is tried once more, not twice at the same time. Leave one of them out.",
                            twin + 1
                        ),
                        _ => continue,
                    }
                }
            };
            problems.push(if asks.len() == 1 {
                problem
            } else {
                format!("Task {}: {problem}", i + 1)
            });
        }
        if problems.is_empty() {
            return None;
        }
        for number in warned {
            if !self.state.repeats_refused.contains(&number) {
                self.state.repeats_refused.push(number);
            }
        }
        Some(if asks.len() == 1 {
            format!("not handed out: {}", problems.join("\n"))
        } else {
            format!(
                "none of the tasks was handed out: {}\nTasks not named here can go out without the ones that are.",
                problems.join("\n")
            )
        })
    }

    /// Keeps what a finished handoff said it did, short, for the team brief.
    pub(super) fn note_summary(&mut self, number: u32, detail: Option<&str>) {
        if let (Some(d), Some(detail)) = (
            self.state
                .delegations
                .iter_mut()
                .find(|d| d.number == number),
            detail.filter(|t| !t.trim().is_empty()),
        ) {
            d.summary = Some(clip_line(detail, TEAM_SUMMARY_CHARS));
        }
    }

    /// What every executor is told about the rest of the team: what earlier handoffs got
    /// done and where, so it builds on that instead of redoing it, and who is working on
    /// which files at the same time, so it stays out of their way.
    pub(super) fn team_brief(&self, beside: &[(String, Vec<String>)]) -> Option<String> {
        let mut lines = Vec::new();
        let done: Vec<&Delegation> = self
            .state
            .delegations
            .iter()
            .filter(|d| matches!(d.outcome.as_deref(), Some("verified" | "finished")))
            .collect();
        let skip = done.len().saturating_sub(TEAM_BRIEF_DONE);
        for d in done.into_iter().skip(skip) {
            let what = clip_line(bare_task(&d.task), 80);
            let area = if d.owns.is_empty() {
                String::new()
            } else {
                format!(" in {}", d.owns.join(", "))
            };
            let said = d
                .summary
                .as_deref()
                .map(|s| format!(": {s}"))
                .unwrap_or_default();
            lines.push(format!("- Done{area}: {what}{said}"));
        }
        let mut now = Vec::new();
        for (what, owns) in beside {
            if owns.is_empty() {
                now.push(format!("- Now, at the same time: {what}"));
            } else {
                now.push(format!(
                    "- Now, at the same time: {what}, which owns {}",
                    owns.join(", ")
                ));
            }
        }
        if lines.is_empty() && now.is_empty() {
            return None;
        }
        let mut text = String::from(
            "The team: you are one of several executors on this goal. Build on what is done rather than redoing it, and leave files that others own alone.",
        );
        for line in lines.iter().chain(&now) {
            text.push('\n');
            text.push_str(line);
        }
        Some(text)
    }

    /// A delegate or side by side task that names a plan step but no task gets the
    /// step's title as its task; the actions follow from `step_plan`.
    /// Tells the planner, once it has looked at the result, that fields it wrote into its
    /// task text were taken out of it, so it gives them on their own next time.
    pub(super) fn note_unpacked(&mut self, fields: &[&str]) {
        if fields.is_empty() {
            return;
        }
        let names: Vec<String> = fields.iter().map(|f| format!("`{f}`")).collect();
        self.pending_notes.push(format!(
            "The runtime took {} out of the lines of your task text and gave them to the executor as fields. Next time give each as its own argument, not inside `task`.",
            names.join(", ")
        ));
    }

    pub(super) fn fill_task_from_step(&self, args: &mut Value) {
        let empty = args
            .get("task")
            .and_then(Value::as_str)
            .is_none_or(|t| t.trim().is_empty());
        let title = args
            .get("step")
            .and_then(Value::as_u64)
            .and_then(|n| self.state.plan.get((n as usize).wrapping_sub(1)))
            .map(|s| s.title.clone());
        if empty && let (Some(title), Some(object)) = (title, args.as_object_mut()) {
            object.insert("task".into(), json!(title));
        }
    }

    /// What a handoff leaves out comes from the phase it names: its briefing and actions,
    /// and, for work that changes files, its owns and checks, when the phase has them.
    pub(super) fn complete_handoff(&self, ask: &mut delegate::DelegateArgs) {
        let Some(phase) = ask.step.and_then(|n| self.state.plan.get(n as usize - 1)) else {
            return;
        };
        if ask.detail.is_empty() {
            ask.detail = phase.detail.clone();
        }
        if ask.actions.is_empty() {
            ask.actions = phase.actions.clone();
        }
        // The phase's files and checks are for the work. Finding something out for it
        // changes none of them and passes no check.
        if reads_only(ask) {
            return;
        }
        if ask.owns.is_empty() {
            ask.owns = phase.owns.clone();
        }
        if ask.checks.is_empty() {
            ask.checks = phase.checks.clone();
        }
    }

    /// The files a handoff should own in place of what it gave: those its task and actions
    /// name, when it gave none or claimed the whole project (one planner gave the project
    /// folder's full path). `None` to keep what it gave.
    pub(super) fn better_owns(
        owns: &[String],
        task: &str,
        actions: &[String],
    ) -> Option<Vec<String>> {
        let unusable =
            owns.is_empty() || owns.iter().any(|p| crate::parallel::claim_key(p).is_none());
        if !unusable {
            return None;
        }
        let named = delegate::inferred_owns(task, actions);
        (!named.is_empty()).then_some(named)
    }

    /// What to do with handoffs found too vague: refuse them, returning the refusal, or,
    /// after `VAGUE_REFUSALS` refusals in a row, let them go as they are, with a note on
    /// what they lacked, returning `None`. The refusal is advice on briefing executors
    /// well; a planner that cannot follow it still has work to hand out.
    pub(super) fn refuse_vague(&mut self, problem: String) -> Option<String> {
        if self.state.vague_streak < VAGUE_REFUSALS {
            self.state.vague_streak += 1;
            return Some(problem);
        }
        self.state.vague_streak = 0;
        self.vague_let_through = true;
        self.pending_notes.push(format!(
            "The runtime handed that work out as it was, after refusing it {VAGUE_REFUSALS} times as too vague. The executor has less to go on, so read its report closely. What it lacked: {}",
            problem
                .strip_prefix("not handed out: an executor's plan is too vague. ")
                .unwrap_or(&problem)
                .split(". Brief each executor")
                .next()
                .unwrap_or("")
        ));
        None
    }

    /// Keeps a refused handoff for `fill_from_refused`. Arguments that were not even an
    /// object hold nothing to keep, and leave an earlier one in place.
    pub(super) fn keep_refused(&mut self, tool: &'static str, args: Value) {
        if args.is_object() {
            self.refused_handoff = Some((tool, args));
        }
    }

    /// Fills a handoff that corrects the one just refused from that one, so the planner
    /// can answer a refusal with only the fields to correct: those it sends replace the
    /// refused handoff's, and the rest are kept. A handoff with a `task` of its own is a
    /// new one, unless that is the same task, or the one that was missing, and it comes
    /// without the briefing and actions a whole handoff has. For `delegate_parallel` each
    /// entry of `tasks` fills the refused entry in its place.
    pub(super) fn fill_from_refused(&mut self, tool: &'static str, args: &mut Value) {
        let Some((was, old)) = &self.refused_handoff else {
            return;
        };
        if *was != tool {
            return;
        }
        fn fill(new: &mut Value, old: &Value) -> bool {
            let task = |from: &Value| from["task"].as_str().unwrap_or("").trim().to_string();
            let (asked, was) = (task(new), task(old));
            let whole = !new["detail"].is_null() || !new["actions"].is_null();
            let corrects = asked.is_empty() || (!whole && (was.is_empty() || was == asked));
            let (true, Some(new), Some(old)) = (corrects, new.as_object_mut(), old.as_object())
            else {
                return false;
            };
            for (key, value) in old {
                new.entry(key.clone()).or_insert_with(|| value.clone());
            }
            true
        }
        let filled = if tool == DELEGATE_TOOL {
            fill(args, old)
        } else {
            let old_tasks = old.get("tasks").and_then(Value::as_array);
            if let Some(object) = args.as_object_mut()
                && let Some(old_tasks) = old_tasks
            {
                for (key, value) in old.as_object().into_iter().flatten() {
                    if key != "tasks" {
                        object.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                }
                let tasks = object
                    .entry("tasks")
                    .or_insert_with(|| Value::Array(Vec::new()));
                match tasks.as_array_mut() {
                    Some(tasks) if tasks.is_empty() => {
                        *tasks = old_tasks.clone();
                        true
                    }
                    Some(tasks) if tasks.len() == old_tasks.len() => {
                        let mut any = false;
                        for (new, old) in tasks.iter_mut().zip(old_tasks) {
                            any |= fill(new, old);
                        }
                        any
                    }
                    _ => false,
                }
            } else {
                false
            }
        };
        if filled {
            self.pending_notes.push(format!(
                "The runtime took the fields you left out of this {tool} call from the handoff it refused just before."
            ));
        }
    }

    /// Whether the whole job is one executor's: one handoff that owns one path, with no
    /// plan or a plan of one phase that owns one path. Such work has no team to brief and
    /// nothing to split, so asking for either only costs the planner a call.
    fn lone_work(plan: &[delegate::PlanStep], asks: &[delegate::DelegateArgs]) -> bool {
        (plan.is_empty() || Self::lone_plan(plan)) && asks.len() == 1 && asks[0].owns.len() == 1
    }

    /// Whether a plan is one phase that owns one path. A phase that names no paths may
    /// still split.
    pub(super) fn lone_plan(plan: &[delegate::PlanStep]) -> bool {
        plan.len() == 1 && plan[0].owns.len() == 1
    }

    /// Why handoffs are too vague to send, when side by side work is offered: each
    /// executor must get a precise plan of its own. A look-around before any work is
    /// handed out, with no area and no actions, may go as it is.
    pub(super) fn vague_handoffs(&self, asks: &[delegate::DelegateArgs]) -> Option<String> {
        if !self.specs.iter().any(|s| s.name == PARALLEL_TOOL) {
            return None;
        }
        let mut problems = Vec::new();
        for (i, ask) in asks.iter().enumerate() {
            let look_around = ask.owns.is_empty()
                && ask.actions.is_empty()
                && self.state.delegations.is_empty()
                && asks.len() == 1;
            if look_around {
                continue;
            }
            let found = delegate::vague_handoff(
                ask,
                &self.state.plan_brief,
                !Self::lone_work(&self.state.plan, asks),
                self.desktop.is_some(),
            );
            if found.is_empty() {
                continue;
            }
            let found = found.join("; ");
            problems.push(if asks.len() > 1 {
                format!("task {}: {found}", i + 1)
            } else {
                found
            });
        }
        (!problems.is_empty()).then(|| {
            format!(
                "not handed out: an executor's plan is too vague. {}. Brief each executor as you would a new colleague who knows nothing of this project: the plan's `brief` (update_plan) for all of them, and in each handoff its own `owns`, `detail`, concrete `actions`, and checks. Keep each one lean, and split work that owns much of the project into several executors side by side. Only a first look-around that changes nothing may leave these out. To fix this, send the same call again with only the fields to add or change, and no `task` (with delegate_parallel, each task's fields in its place in `tasks`): the runtime keeps the rest of this handoff, and drops a field sent as null.",
                problems.join(". ")
            )
        })
    }

    /// The plan's brief, and a handoff's briefing and actions, as its executor's own
    /// plan. The brief goes to every executor.
    pub(super) fn executor_plan(&self, ask: &delegate::DelegateArgs) -> Option<String> {
        let mut text = String::new();
        if !self.state.plan_brief.is_empty() {
            text.push_str("About the project, for every executor on it:\n");
            text.push_str(&self.state.plan_brief);
            text.push_str("\n\n");
        }
        if let Some((n, phase)) = ask
            .step
            .and_then(|n| self.state.plan.get(n as usize - 1).map(|p| (n, p)))
        {
            text.push_str(&format!(
                "This is part of phase {n} of the planner's plan: {}.\n\n",
                phase.title
            ));
        }
        if ask.report_only {
            text.push_str(REPORT_ONLY);
            text.push_str("\n\n");
        }
        if !ask.detail.is_empty() {
            text.push_str("Why this work, and how it fits:\n");
            text.push_str(&ask.detail);
            text.push_str("\n\n");
        }
        if !ask.reads.is_empty() {
            text.push_str(&format!(
                "Read these first, all in one reply{}: {}\n\n",
                if reads_only(ask) {
                    ""
                } else {
                    ", and then start changing files. Read anything else only when a step cannot be done without it"
                },
                ask.reads.join(", ")
            ));
        }
        if !ask.actions.is_empty() {
            // Said here, beside the plan, as well as in the system prompt: an executor
            // reads its task more closely than its standing instructions.
            text.push_str(&format!(
                "Keep this plan marked as you work: call {} with the step you start as running and each step you finish as done, in the same reply as your next call. The person watching sees it.\n",
                delegate::MARK_TOOL
            ));
            text.push_str(delegate::PLAN_MARKER);
            for (i, action) in ask.actions.iter().enumerate() {
                text.push_str(&format!("\n{}. {action}", i + 1));
            }
        }
        let text = text.trim_end().to_string();
        (!text.is_empty()).then_some(text)
    }

    /// A lone handoff, when side by side work is offered, is sent back once per phase, so
    /// the planner splits it into pieces that run at the same time. Sent again, it goes.
    /// A first look-around goes at once.
    pub(super) fn could_go_side_by_side(&mut self, ask: &delegate::DelegateArgs) -> Option<String> {
        // On a run with the desktop, delegate is how work gets the screen, one executor at
        // a time, so a lone handoff is not sent back to be split.
        if !self.specs.iter().any(|s| s.name == PARALLEL_TOOL) || self.desktop.is_some() {
            return None;
        }
        if ask.owns.is_empty() && ask.actions.is_empty() && self.state.delegations.is_empty() {
            return None;
        }
        // One file cannot be split into pieces that own separate files, and neither can
        // work that changes none.
        if ask.owns.len() == 1 || reads_only(ask) {
            return None;
        }
        let key = ask.step.unwrap_or(0);
        if self.state.lone_refused.contains(&key) {
            return None;
        }
        self.state.lone_refused.push(key);
        Some(format!(
            "not handed out yet: this is one executor alone. If the work splits into pieces that own separate files, hand them out together in one {PARALLEL_TOOL} call, each with its own small plan, so they run at the same time and each stays lean. If it truly cannot be split, needs an earlier piece's result, or needs the mouse and keyboard, call delegate again with it and it goes."
        ))
    }
}
