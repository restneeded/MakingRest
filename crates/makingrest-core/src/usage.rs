//! Token counts for a run: what was sent and received, and how full the context is.
//!
//! Every model reply is logged with the provider's usage. The totals here are the sums of
//! those, so they survive a resume and match what the log shows. `RunState` keeps a copy
//! so the numbers are also in the task store.

use crate::eventlog::{Event, EventKind};
use makingrest_memory::{Fingerprint, RecordId, RunFailure};
use serde::{Deserialize, Serialize};

/// Tokens spent so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenTotals {
    /// Tokens the provider read, cached ones included.
    pub input: u64,
    pub output: u64,
    /// The part of `input` served from a cache, when the provider reports it.
    pub cached: u64,
    /// Model calls that reported usage.
    pub requests: u64,
    /// What the calls with a known cost cost, in millionths of a US dollar.
    pub cost_micros: u64,
    /// Calls whose cost is not known: the provider did not report it and the config
    /// file sets no price for the model. When this is above 0, `cost_micros` is less
    /// than the real cost.
    pub unpriced: u64,
}

impl TokenTotals {
    pub fn add(&mut self, input: u64, output: u64, cached: u64) {
        self.input += input;
        self.output += output;
        self.cached += cached;
        self.requests += 1;
    }

    /// Adds `other` to these totals.
    pub fn merge(&mut self, other: &TokenTotals) {
        self.input += other.input;
        self.output += other.output;
        self.cached += other.cached;
        self.requests += other.requests;
        self.cost_micros += other.cost_micros;
        self.unpriced += other.unpriced;
    }

    /// Adds the cost of one call, or counts it as unpriced.
    pub fn add_cost(&mut self, cost_micros: Option<u64>) {
        match cost_micros {
            Some(cost) => self.cost_micros += cost,
            None => self.unpriced += 1,
        }
    }

    /// Adds a usage object from the log: tokens and cost.
    pub(crate) fn add_logged(&mut self, usage: &serde_json::Value) {
        let (Some(input), Some(output)) = (
            number(usage, "prompt_tokens"),
            number(usage, "completion_tokens"),
        ) else {
            return;
        };
        self.add(input, output, number(usage, "cached_tokens").unwrap_or(0));
        self.add_cost(number(usage, "cost_micros"));
    }

    /// The cost as text, such as `$0.42`, `at least $0.42` when some calls had no price,
    /// or None when no call had one.
    pub fn cost_text(&self) -> Option<String> {
        if self.requests == 0 || self.unpriced == self.requests {
            return None;
        }
        let money = dollars(self.cost_micros);
        Some(if self.unpriced > 0 {
            format!("at least {money}")
        } else {
            money
        })
    }
}

/// Millionths of a dollar as text: cents for a dollar or more, more places below that.
pub fn dollars(micros: u64) -> String {
    let d = micros as f64 / 1e6;
    if micros == 0 {
        "$0.00".into()
    } else if d >= 1.0 {
        format!("${d:.2}")
    } else if d >= 0.01 {
        format!("${d:.3}")
    } else {
        format!("${d:.4}")
    }
}

/// What the window and the run list show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct TokenStats {
    pub totals: TokenTotals,
    /// Tokens in the conversation now.
    pub context_tokens: u64,
    /// The model's context window, when it is known.
    pub context_limit: Option<u64>,
    /// The conversation is compacted when it reaches this many tokens.
    pub compact_at: Option<u64>,
    /// Memory text put in front of the model, by phase.
    pub memory: MemoryTokens,
}

/// Estimated tokens of memory text injected into a run, by phase, read from the
/// `Memory` events with `action` set to `injected`. Each injection is counted once,
/// although the text stays in the conversation and is sent again with every later
/// request until a compaction drops it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryTokens {
    pub start: u64,
    pub step: u64,
    pub stuck: u64,
    pub compaction: u64,
    pub pull: u64,
    /// The game memory brief, at run start or when a target is detected.
    pub game: u64,
    /// Tool profile update notes injected when auto-detection changes the profile.
    pub profile: u64,
    /// How many injections there were.
    pub injections: u64,
}

impl MemoryTokens {
    pub fn total(&self) -> u64 {
        self.start + self.step + self.stuck + self.compaction + self.pull + self.game + self.profile
    }

    /// Memory tokens as a share of the input tokens the provider reported. None when
    /// there were no input tokens.
    pub fn share_of(&self, input: u64) -> Option<f64> {
        (input > 0).then(|| self.total() as f64 / input as f64)
    }

    pub fn add(&mut self, other: &MemoryTokens) {
        self.start += other.start;
        self.step += other.step;
        self.stuck += other.stuck;
        self.compaction += other.compaction;
        self.pull += other.pull;
        self.game += other.game;
        self.profile += other.profile;
        self.injections += other.injections;
    }
}

/// The memory tokens in a log.
pub fn memory_tokens_from_events(events: &[Event]) -> MemoryTokens {
    let mut memory = MemoryTokens::default();
    for event in events.iter().filter(|e| e.kind == EventKind::Memory) {
        let action = event.data["action"].as_str().unwrap_or("");
        let phase = event.data["phase"].as_str();
        if action != "injected" && !(action == "profile" && phase == Some("profile")) {
            continue;
        }
        let tokens = number(&event.data, "tokens").unwrap_or(0);
        let slot = match phase {
            Some("start") => &mut memory.start,
            Some("step") => &mut memory.step,
            Some("stuck") => &mut memory.stuck,
            Some("compaction") => &mut memory.compaction,
            Some("pull") => &mut memory.pull,
            Some("game") => &mut memory.game,
            Some("profile") => &mut memory.profile,
            _ => continue,
        };
        *slot += tokens;
        memory.injections += 1;
    }
    memory
}

/// The failures in a log, in order, each with the records injected before it. This is
/// what `makingrest_memory::repeat_stats` needs to compute `repeat_rate`.
///
/// Failures at step 0 are left out. They come from the checks the runtime runs before the
/// first step, which fail because the goal is not met yet, not because something was
/// tried and went wrong, so they would count as a repeat on every run of the same goal.
pub fn failures_from_events(events: &[Event]) -> Vec<RunFailure> {
    let mut shown: Vec<RecordId> = Vec::new();
    let mut failures = Vec::new();
    for event in events.iter().filter(|e| e.kind == EventKind::Memory) {
        match event.data["action"].as_str() {
            Some("injected") => {
                for id in event.data["records"].as_array().into_iter().flatten() {
                    if let Some(id) = id.as_u64().map(RecordId)
                        && !shown.contains(&id)
                    {
                        shown.push(id);
                    }
                }
            }
            Some("failure_recorded" | "failure_repeated") => {
                if event.data["step"].as_u64() == Some(0) {
                    continue;
                }
                if let Some(fp) = event.data["fingerprint"].as_str() {
                    failures.push(RunFailure {
                        fingerprint: Fingerprint::from_normalized(fp),
                        shown_before: shown.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    failures
}

fn number(data: &serde_json::Value, key: &str) -> Option<u64> {
    data.get(key).and_then(serde_json::Value::as_u64)
}

/// The sums of the usage in the log.
pub fn totals_from_events(events: &[Event]) -> TokenTotals {
    let mut totals = TokenTotals::default();
    // The finish audit is a call to the run's own model too.
    for event in events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::ModelMessage | EventKind::Requirements))
    {
        totals.add_logged(&event.data["usage"]);
    }
    totals
}

/// Tokens one model spent in a run, in one role.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RoleTokens {
    /// `planner` or `executor` when the run handed work off, else `model`.
    pub role: String,
    pub model: String,
    pub totals: TokenTotals,
}

/// Tokens by role and model, the run's own model first. A run that handed work to an
/// executor has its executor runs' replies in its log as `Executor` events; those are
/// counted under `executor`. The model name comes from the latest start or resume.
pub fn role_totals(events: &[Event]) -> Vec<RoleTokens> {
    let mut fold = UsageFold::default();
    events.iter().for_each(|e| fold.add(e));
    fold.roles()
}

/// Totals plus the size of the conversation at the last point the log shows it.
pub fn stats_from_events(events: &[Event]) -> TokenStats {
    let mut fold = UsageFold::default();
    events.iter().for_each(|e| fold.add(e));
    fold.stats()
}

/// What a run has done so far, across all its sessions, read from its log. Kept beside
/// the token totals so a run that takes more calls, resets, or time than it used to shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct RunMetrics {
    /// Steps used by the whole run, which is what its step limit is measured against. A
    /// step whose model call failed counts, so this can be more than the replies.
    pub steps: u64,
    /// Model replies, the executors' and the planner's answers to them included.
    pub model_calls: u64,
    /// The part of `model_calls` executors made.
    pub delegated_model_calls: u64,
    /// Tool calls, the executors' included.
    pub tool_calls: u64,
    /// The part of `tool_calls` executors made.
    pub delegated_tool_calls: u64,
    /// Conversation resets, the executors' included.
    pub compactions: u64,
    /// Executor runs started.
    pub delegated_runs: u64,
    /// 1 for the first run, plus one per resume.
    pub sessions: u64,
    /// Time spent working. The gaps between sessions do not count, as for the time limit.
    pub active_ms: u64,
}

/// What a run's log says it did.
pub fn metrics_from_events(events: &[Event]) -> RunMetrics {
    let mut fold = UsageFold::default();
    events.iter().for_each(|e| fold.add(e));
    fold.metrics()
}

/// The `end` label of a run's log, or None while it goes, after a kill, and once it has
/// been resumed.
pub fn last_end(events: &[Event]) -> Option<&str> {
    let last = events
        .iter()
        .rev()
        .find(|e| matches!(e.kind, EventKind::RunEnded | EventKind::RunResumed))?;
    match last.kind {
        EventKind::RunEnded => last.data["end"].as_str(),
        _ => None,
    }
}

/// How a run ended, in plain words, from the `end` label in its log. A label this version
/// does not know is shown as it is.
pub fn end_label(end: &str) -> String {
    match end {
        "step_budget" => "step limit reached",
        "wall_clock" => "time limit reached",
        "model_stopped" => "model stopped early",
        "model_failed" => "model error",
        "context_exhausted" => "context full",
        other => return other.replace('_', " "),
    }
    .to_string()
}

/// Which of a run's limits leave it nothing to do, given what it has used. Both count the
/// whole run, so resuming it under a spent limit would only end it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpentBudget {
    pub steps: bool,
    pub time: bool,
}

impl RunMetrics {
    /// None when a run with these limits can go on.
    pub fn spent(&self, max_steps: u32, max_wall_secs: u64) -> Option<SpentBudget> {
        let spent = SpentBudget {
            steps: self.steps >= u64::from(max_steps),
            time: self.active_ms >= max_wall_secs.saturating_mul(1000),
        };
        (spent.steps || spent.time).then_some(spent)
    }
}

/// Follows the sessions and steps of a run for `RunMetrics`.
#[derive(Debug, Clone, Default)]
struct MetricsFold {
    seen: RunMetrics,
    /// When the current session started.
    session_start: Option<u64>,
    /// Time spent in the sessions before it.
    earlier_ms: u64,
    last_ms: u64,
}

impl MetricsFold {
    fn add(&mut self, event: &Event) {
        let d = &event.data;
        // The person accepting a run is no part of a session, however long after it came.
        if d.get("accepted_by").is_some() {
            return;
        }
        let m = &mut self.seen;
        if let Some(step) = number(d, "step") {
            m.steps = m.steps.max(step);
        }
        match event.kind {
            EventKind::RunStarted | EventKind::RunResumed => {
                if let Some(start) = self.session_start {
                    self.earlier_ms += self.last_ms.saturating_sub(start);
                }
                self.session_start = Some(event.at_ms);
                m.sessions += 1;
            }
            EventKind::ModelMessage => m.model_calls += 1,
            EventKind::Requirements if d["replied"] == true => m.model_calls += 1,
            EventKind::ToolCall => m.tool_calls += 1,
            EventKind::Compaction => m.compactions += 1,
            // Only the inner kind is needed, so its data is not copied out.
            EventKind::Executor => match d["kind"].as_str().unwrap_or("") {
                "run_started" => m.delegated_runs += 1,
                "model_message" => {
                    m.model_calls += 1;
                    m.delegated_model_calls += 1;
                }
                "tool_call" => {
                    m.tool_calls += 1;
                    m.delegated_tool_calls += 1;
                }
                "compaction" => m.compactions += 1,
                "advice" if d["data"]["usage"].is_object() => m.model_calls += 1,
                _ => {}
            },
            _ => {}
        }
        self.last_ms = event.at_ms;
    }

    fn metrics(&self) -> RunMetrics {
        let session = self
            .session_start
            .map_or(0, |start| self.last_ms.saturating_sub(start));
        RunMetrics {
            active_ms: self.earlier_ms + session,
            ..self.seen
        }
    }
}

/// Whose spend a role entry is, before it is known whether the run handed work off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spender {
    /// The run's own model: `planner` if it handed work off, else `model`.
    Own,
    Executor,
    /// The planner answering an executor.
    Planner,
}

/// `stats_from_events` and `role_totals` taken in one event at a time, so a log can be
/// followed as it grows without keeping its events. The window summarizing a long run
/// uses it, reading only the lines written since it last looked.
#[derive(Debug, Clone, Default)]
pub struct UsageFold {
    stats: TokenStats,
    model: String,
    executor_models: Vec<(u32, String)>,
    delegated: bool,
    roles: Vec<(Spender, String, TokenTotals)>,
    metrics: MetricsFold,
}

impl UsageFold {
    pub fn add(&mut self, event: &Event) {
        self.metrics.add(event);
        let d = &event.data;
        match event.kind {
            EventKind::RunStarted => {
                self.stats.compact_at = number(d, "compact_at_tokens");
                self.stats.context_limit = number(d, "context_window");
                if let Some(name) = d["model"].as_str() {
                    self.model = name.to_string();
                }
            }
            EventKind::RunResumed => {
                if let Some(name) = d["model"].as_str() {
                    self.model = name.to_string();
                }
            }
            // The person changed the run's own model while it went.
            EventKind::Settings if d.get("planner").is_some() => {
                if let Some(name) = d["model"].as_str() {
                    self.model = name.to_string();
                }
                if let Some(at) = number(d, "compact_at_tokens") {
                    self.stats.compact_at = Some(at);
                }
                if let Some(window) = number(d, "context_window") {
                    self.stats.context_limit = Some(window);
                }
            }
            EventKind::ModelMessage => {
                self.stats.totals.add_logged(&d["usage"]);
                if let Some(tokens) = number(&d["context"], "tokens") {
                    self.stats.context_tokens = tokens;
                }
                if let Some(limit) = number(&d["context"], "limit") {
                    self.stats.context_limit = Some(limit);
                }
                if let Some(at) = number(&d["context"], "compact_at") {
                    self.stats.compact_at = Some(at);
                }
                let model = self.model.clone();
                self.spend(Spender::Own, &model, &d["usage"]);
            }
            EventKind::Requirements => {
                self.stats.totals.add_logged(&d["usage"]);
                let model = self.model.clone();
                self.spend(Spender::Own, &model, &d["usage"]);
            }
            EventKind::Compaction => {
                if let Some(after) = number(d, "after_tokens") {
                    self.stats.context_tokens = after;
                }
            }
            EventKind::Memory if d["action"] == "injected" || d["action"] == "profile" => {
                let tokens = number(d, "tokens").unwrap_or(0);
                let memory = &mut self.stats.memory;
                let slot = match d["phase"].as_str() {
                    Some("start") => &mut memory.start,
                    Some("step") => &mut memory.step,
                    Some("stuck") => &mut memory.stuck,
                    Some("compaction") => &mut memory.compaction,
                    Some("pull") => &mut memory.pull,
                    Some("game") => &mut memory.game,
                    Some("profile") => &mut memory.profile,
                    _ => return,
                };
                *slot += tokens;
                memory.injections += 1;
            }
            EventKind::Executor => {
                self.delegated = true;
                let Some((number, inner)) = crate::eventlog::unwrap_executor(event) else {
                    return;
                };
                match inner.kind {
                    EventKind::RunStarted => {
                        let name = inner.data["model"].as_str().unwrap_or("").to_string();
                        self.executor_models.retain(|(n, _)| *n != number);
                        self.executor_models.push((number, name));
                    }
                    EventKind::ModelMessage => {
                        let name = self
                            .executor_models
                            .iter()
                            .find(|(n, _)| *n == number)
                            .map_or("", |(_, m)| m.as_str())
                            .to_string();
                        self.spend(Spender::Executor, &name, &inner.data["usage"]);
                    }
                    // The planner answering an executor's question is the planner's spend.
                    EventKind::Advice => {
                        let model = self.model.clone();
                        self.spend(Spender::Planner, &model, &inner.data["usage"]);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn spend(&mut self, who: Spender, model: &str, usage: &serde_json::Value) {
        if number(usage, "prompt_tokens").is_none() || number(usage, "completion_tokens").is_none()
        {
            return;
        }
        match self
            .roles
            .iter_mut()
            .find(|(w, m, _)| *w == who && m == model)
        {
            Some((_, _, totals)) => totals.add_logged(usage),
            None => {
                let mut totals = TokenTotals::default();
                totals.add_logged(usage);
                self.roles.push((who, model.to_string(), totals));
            }
        }
    }

    pub fn stats(&self) -> TokenStats {
        self.stats
    }

    /// What the events taken in so far say the run did.
    pub fn metrics(&self) -> RunMetrics {
        self.metrics.metrics()
    }

    /// As `role_totals` gives them. The run's own spend is named once it is known
    /// whether it handed work off, and the planner's own replies and its answers to
    /// executors land in one entry when they are the same model.
    pub fn roles(&self) -> Vec<RoleTokens> {
        let own = if self.delegated { "planner" } else { "model" };
        let mut out: Vec<RoleTokens> = Vec::new();
        for (who, model, totals) in &self.roles {
            let role = match who {
                Spender::Own => own,
                Spender::Executor => "executor",
                Spender::Planner => "planner",
            };
            match out.iter_mut().find(|r| r.role == role && &r.model == model) {
                Some(r) => r.totals.merge(totals),
                None => out.push(RoleTokens {
                    role: role.to_string(),
                    model: model.clone(),
                    totals: *totals,
                }),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tokens_are_split_between_the_planner_and_the_executor() {
        let usage = |input: u64| json!({"prompt_tokens": input, "completion_tokens": 10});
        let wrapped = |number: u32, kind: &str, data: serde_json::Value| Event {
            seq: 0,
            at_ms: 0,
            kind: EventKind::Executor,
            data: json!({"executor": number, "kind": kind, "data": data}),
        };
        let plain = |kind: EventKind, data: serde_json::Value| Event {
            seq: 0,
            at_ms: 0,
            kind,
            data,
        };
        let events = vec![
            plain(EventKind::RunStarted, json!({"model": "opus"})),
            plain(EventKind::ModelMessage, json!({"usage": usage(100)})),
            wrapped(1, "run_started", json!({"model": "haiku"})),
            wrapped(1, "model_message", json!({"usage": usage(20)})),
            wrapped(1, "model_message", json!({"usage": usage(30)})),
            wrapped(1, "advice", json!({"usage": usage(7)})),
            plain(EventKind::ModelMessage, json!({"usage": usage(200)})),
        ];
        let roles = role_totals(&events);
        assert_eq!(roles.len(), 2);
        assert_eq!(
            (roles[0].role.as_str(), roles[0].model.as_str()),
            ("planner", "opus")
        );
        // The planner's own turns plus its answer to the executor's question.
        assert_eq!(roles[0].totals.input, 307);
        assert_eq!(roles[0].totals.requests, 3);
        assert_eq!(
            (roles[1].role.as_str(), roles[1].model.as_str()),
            ("executor", "haiku")
        );
        assert_eq!(roles[1].totals.input, 50);
        assert_eq!(roles[1].totals.requests, 2);
        // The planner's own conversation leaves the executor and its questions out.
        assert_eq!(totals_from_events(&events).input, 300);
        let alone = role_totals(&events[..2]);
        assert_eq!(alone[0].role, "model");
    }

    fn event(seq: u64, kind: EventKind, data: serde_json::Value) -> Event {
        Event {
            seq,
            at_ms: seq,
            kind,
            data,
        }
    }

    #[test]
    fn costs_add_up_and_say_when_some_replies_had_no_price() {
        let reply = |seq, usage: serde_json::Value| {
            event(seq, EventKind::ModelMessage, json!({"usage": usage}))
        };
        let priced = vec![
            reply(
                1,
                json!({"prompt_tokens": 10, "completion_tokens": 1, "cost_micros": 420_000}),
            ),
            reply(
                2,
                json!({"prompt_tokens": 10, "completion_tokens": 1, "cost_micros": 5_000}),
            ),
        ];
        let totals = totals_from_events(&priced);
        assert_eq!(totals.cost_micros, 425_000);
        assert_eq!(totals.cost_text().as_deref(), Some("$0.425"));
        let mut mixed = priced;
        mixed.push(reply(
            3,
            json!({"prompt_tokens": 10, "completion_tokens": 1}),
        ));
        assert_eq!(
            totals_from_events(&mixed).cost_text().as_deref(),
            Some("at least $0.425")
        );
        let free = vec![reply(
            1,
            json!({"prompt_tokens": 10, "completion_tokens": 1, "cost_micros": 0}),
        )];
        assert_eq!(
            totals_from_events(&free).cost_text().as_deref(),
            Some("$0.00")
        );
        assert_eq!(dollars(12_340_000), "$12.34");
        assert_eq!(dollars(1_234), "$0.0012");
    }

    #[test]
    fn totals_add_up_and_context_follows_the_last_event() {
        let events = vec![
            event(
                0,
                EventKind::RunStarted,
                json!({"compact_at_tokens": 256000, "context_window": 400000}),
            ),
            event(
                1,
                EventKind::ModelMessage,
                json!({
                    "usage": {"prompt_tokens": 1000, "completion_tokens": 50, "cached_tokens": 200},
                    "context": {"tokens": 1050, "limit": 400000, "compact_at": 256000},
                }),
            ),
            event(
                2,
                EventKind::ModelMessage,
                json!({
                    "usage": {"prompt_tokens": 1500, "completion_tokens": 70},
                    "context": {"tokens": 1570, "limit": 400000, "compact_at": 256000},
                }),
            ),
            event(3, EventKind::ModelMessage, json!({"usage": null})),
        ];
        let stats = stats_from_events(&events);
        assert_eq!(stats.totals.input, 2500);
        assert_eq!(stats.totals.output, 120);
        assert_eq!(stats.totals.cached, 200);
        assert_eq!(stats.totals.requests, 2);
        // Neither reply logged a cost, so there is no price to show.
        assert_eq!(stats.totals.unpriced, 2);
        assert_eq!(stats.totals.cost_text(), None);
        assert_eq!(stats.context_tokens, 1570);
        assert_eq!(stats.context_limit, Some(400000));
        assert_eq!(stats.compact_at, Some(256000));
        let mut after = events;
        after.push(event(
            4,
            EventKind::Compaction,
            json!({"after_tokens": 900}),
        ));
        assert_eq!(stats_from_events(&after).context_tokens, 900);
    }

    #[test]
    fn memory_tokens_add_up_by_phase_and_failures_see_what_was_shown() {
        let events = vec![
            event(
                1,
                EventKind::Memory,
                json!({"action": "injected", "phase": "start", "records": [4], "tokens": 120}),
            ),
            event(
                2,
                EventKind::Memory,
                json!({"action": "failure_recorded", "fingerprint": "fp:a", "record": 9}),
            ),
            event(
                3,
                EventKind::Memory,
                json!({"action": "injected", "phase": "step", "records": [9, 4], "tokens": 40}),
            ),
            event(
                4,
                EventKind::Memory,
                json!({"action": "injected", "phase": "stuck", "records": [], "tokens": 15}),
            ),
            event(
                5,
                EventKind::Memory,
                json!({"action": "failure_repeated", "fingerprint": "fp:a", "record": 9}),
            ),
            event(
                6,
                EventKind::Memory,
                json!({"action": "briefing", "records": [4]}),
            ),
            event(
                6,
                EventKind::Memory,
                json!({"action": "profile", "phase": "profile", "tokens": 30}),
            ),
            event(
                6,
                EventKind::Memory,
                json!({"action": "failure_recorded", "fingerprint": "fp:start", "step": 0}),
            ),
            event(
                7,
                EventKind::ModelMessage,
                json!({"usage": {"prompt_tokens": 1000, "completion_tokens": 10}}),
            ),
        ];
        let stats = stats_from_events(&events);
        assert_eq!(stats.memory.start, 120);
        assert_eq!(stats.memory.step, 40);
        assert_eq!(stats.memory.stuck, 15);
        assert_eq!(stats.memory.profile, 30);
        assert_eq!(stats.memory.total(), 205);
        assert_eq!(stats.memory.injections, 4);
        assert_eq!(stats.memory.share_of(stats.totals.input), Some(0.205));
        let direct = memory_tokens_from_events(&events);
        assert_eq!(direct.profile, 30);
        assert_eq!(direct.total(), 205);

        let failures = failures_from_events(&events);
        assert_eq!(failures.len(), 2);
        assert_eq!(failures[0].shown_before, vec![RecordId(4)]);
        assert_eq!(failures[1].shown_before, vec![RecordId(4), RecordId(9)]);
    }

    #[test]
    fn the_finish_audit_is_counted_and_a_later_acceptance_takes_no_time() {
        let at = |at_ms: u64, kind: EventKind, data: serde_json::Value| Event {
            seq: 0,
            at_ms,
            kind,
            data,
        };
        let usage = json!({"prompt_tokens": 100, "completion_tokens": 10});
        let events = [
            at(0, EventKind::RunStarted, json!({"model": "m"})),
            at(
                1_000,
                EventKind::ModelMessage,
                json!({"step": 1, "usage": usage}),
            ),
            at(
                2_000,
                EventKind::Requirements,
                json!({"step": 1, "action": "audit", "replied": true, "usage": usage}),
            ),
            at(2_000, EventKind::RunEnded, json!({"end": "needs_review"})),
            at(
                9_000_000,
                EventKind::Requirements,
                json!({"action": "accepted", "accepted_by": "person"}),
            ),
            at(
                9_000_000,
                EventKind::RunEnded,
                json!({"end": "finished", "accepted_by": "person"}),
            ),
        ];
        assert_eq!(totals_from_events(&events).input, 200);
        assert_eq!(stats_from_events(&events).totals.input, 200);
        assert_eq!(role_totals(&events)[0].totals.requests, 2);
        let metrics = metrics_from_events(&events);
        assert_eq!((metrics.model_calls, metrics.steps), (2, 1));
        assert_eq!(metrics.active_ms, 2_000);
    }

    #[test]
    fn metrics_count_the_whole_run_and_leave_out_the_gaps_between_sessions() {
        let at = |at_ms, kind, data| Event {
            seq: 0,
            at_ms,
            kind,
            data,
        };
        let inner = |at_ms, kind: &str, data: serde_json::Value| {
            at(
                at_ms,
                EventKind::Executor,
                json!({"executor": 1, "kind": kind, "data": data}),
            )
        };
        let mut events = vec![
            at(1_000, EventKind::RunStarted, json!({})),
            at(1_500, EventKind::ModelMessage, json!({"step": 1})),
            at(1_600, EventKind::ToolCall, json!({"step": 1})),
            inner(1_700, "run_started", json!({})),
            // An executor's own steps are not the run's.
            inner(1_800, "model_message", json!({"step": 9})),
            inner(1_850, "tool_call", json!({"step": 9})),
            inner(1_900, "advice", json!({"usage": {"prompt_tokens": 1}})),
            inner(1_950, "advice", json!({"error": "no answer"})),
            at(2_000, EventKind::Compaction, json!({"step": 1})),
            // The step was used although no reply came.
            at(3_000, EventKind::ModelError, json!({"step": 2})),
            at(3_000, EventKind::RunEnded, json!({"end": "step_budget"})),
        ];
        let first = metrics_from_events(&events);
        assert_eq!(
            first,
            RunMetrics {
                steps: 2,
                model_calls: 3,
                delegated_model_calls: 1,
                tool_calls: 2,
                delegated_tool_calls: 1,
                compactions: 1,
                delegated_runs: 1,
                sessions: 1,
                active_ms: 2_000,
            }
        );
        assert_eq!(last_end(&events), Some("step_budget"));
        // Resumed an hour later: only the time it worked is added, and it has not ended.
        events.push(at(3_603_000, EventKind::RunResumed, json!({"steps": 2})));
        events.push(at(3_603_500, EventKind::ModelMessage, json!({"step": 3})));
        let second = metrics_from_events(&events);
        assert_eq!(
            (second.steps, second.sessions, second.active_ms),
            (3, 2, 2_500)
        );
        assert_eq!(last_end(&events), None);
    }

    #[test]
    fn a_limit_is_spent_once_the_whole_run_has_used_it() {
        let used = RunMetrics {
            steps: 50,
            active_ms: 60_000,
            ..Default::default()
        };
        assert_eq!(used.spent(51, 61), None);
        let steps = used.spent(50, 61).unwrap();
        assert!(steps.steps && !steps.time);
        let time = used.spent(51, 60).unwrap();
        assert!(!time.steps && time.time);
    }

    #[test]
    fn ends_read_plainly() {
        for (end, label) in [
            ("verified", "verified"),
            ("finished", "finished"),
            ("needs_review", "needs review"),
            ("step_budget", "step limit reached"),
            ("wall_clock", "time limit reached"),
            ("stopped", "stopped"),
            ("stuck", "stuck"),
            ("model_stopped", "model stopped early"),
            ("model_failed", "model error"),
            ("context_exhausted", "context full"),
            ("something_new", "something new"),
        ] {
            assert_eq!(end_label(end), label);
        }
    }

    #[test]
    fn an_old_log_without_usage_has_zero_totals() {
        let events = vec![event(1, EventKind::ModelMessage, json!({"text": "hi"}))];
        assert_eq!(stats_from_events(&events), TokenStats::default());
    }
}
