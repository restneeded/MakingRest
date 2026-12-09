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
}

impl TokenTotals {
    pub fn add(&mut self, input: u64, output: u64, cached: u64) {
        self.input += input;
        self.output += output;
        self.cached += cached;
        self.requests += 1;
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
    /// How many injections there were.
    pub injections: u64,
}

impl MemoryTokens {
    pub fn total(&self) -> u64 {
        self.start + self.step + self.stuck + self.compaction + self.pull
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
        self.injections += other.injections;
    }
}

/// The memory tokens in a log.
pub fn memory_tokens_from_events(events: &[Event]) -> MemoryTokens {
    let mut memory = MemoryTokens::default();
    for event in events.iter().filter(|e| e.kind == EventKind::Memory) {
        if event.data["action"] != "injected" {
            continue;
        }
        let tokens = number(&event.data, "tokens").unwrap_or(0);
        let slot = match event.data["phase"].as_str() {
            Some("start") => &mut memory.start,
            Some("step") => &mut memory.step,
            Some("stuck") => &mut memory.stuck,
            Some("compaction") => &mut memory.compaction,
            Some("pull") => &mut memory.pull,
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
    for event in events.iter().filter(|e| e.kind == EventKind::ModelMessage) {
        let usage = &event.data["usage"];
        if let (Some(input), Some(output)) = (
            number(usage, "prompt_tokens"),
            number(usage, "completion_tokens"),
        ) {
            totals.add(input, output, number(usage, "cached_tokens").unwrap_or(0));
        }
    }
    totals
}

/// Totals plus the size of the conversation at the last point the log shows it.
pub fn stats_from_events(events: &[Event]) -> TokenStats {
    let mut stats = TokenStats {
        totals: totals_from_events(events),
        memory: memory_tokens_from_events(events),
        ..TokenStats::default()
    };
    for event in events {
        match event.kind {
            EventKind::RunStarted => {
                stats.compact_at = number(&event.data, "compact_at_tokens");
                stats.context_limit = number(&event.data, "context_window");
            }
            EventKind::ModelMessage => {
                if let Some(tokens) = number(&event.data["context"], "tokens") {
                    stats.context_tokens = tokens;
                }
                if let Some(limit) = number(&event.data["context"], "limit") {
                    stats.context_limit = Some(limit);
                }
                if let Some(at) = number(&event.data["context"], "compact_at") {
                    stats.compact_at = Some(at);
                }
            }
            EventKind::Compaction => {
                if let Some(after) = number(&event.data, "after_tokens") {
                    stats.context_tokens = after;
                }
            }
            _ => {}
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(seq: u64, kind: EventKind, data: serde_json::Value) -> Event {
        Event {
            seq,
            at_ms: seq,
            kind,
            data,
        }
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
        assert_eq!(stats.memory.total(), 175);
        assert_eq!(stats.memory.injections, 3);
        assert_eq!(stats.memory.share_of(stats.totals.input), Some(0.175));

        let failures = failures_from_events(&events);
        assert_eq!(failures.len(), 2);
        assert_eq!(failures[0].shown_before, vec![RecordId(4)]);
        assert_eq!(failures[1].shown_before, vec![RecordId(4), RecordId(9)]);
    }

    #[test]
    fn an_old_log_without_usage_has_zero_totals() {
        let events = vec![event(1, EventKind::ModelMessage, json!({"text": "hi"}))];
        assert_eq!(stats_from_events(&events), TokenStats::default());
    }
}
