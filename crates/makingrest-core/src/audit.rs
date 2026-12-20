//! `makingrest audit`: where a run's tokens and steps went, read from its event log.
//!
//! The numbers are the ones that show a harness problem rather than a model problem:
//! how much of the input the provider's cache served, how many replies had no tool call,
//! how often memory showed the same records, how executors ended, and which tools sent
//! the most text back. Everything comes from the log; nothing is recomputed or guessed.

use crate::eventlog::{Event, EventKind};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// Tokens and replies for one role, the planner (or a run without an executor) or the
/// executors.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RoleAudit {
    pub calls: u64,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub completion_tokens: u64,
    /// Replies that had no tool call.
    pub idle_replies: u64,
    /// The biggest prompt one call sent.
    pub largest_prompt: u64,
}

impl RoleAudit {
    /// The share of input the provider's cache served, 0 to 100.
    pub fn cache_percent(&self) -> u64 {
        (self.cached_tokens * 100)
            .checked_div(self.prompt_tokens)
            .unwrap_or(0)
    }
}

/// Text one tool sent back to the model over the run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ToolAudit {
    pub calls: u64,
    pub chars: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Audit {
    pub planner: RoleAudit,
    pub executors: RoleAudit,
    /// Memory briefings put in front of the model, and their characters.
    pub briefings: u64,
    pub briefing_chars: u64,
    /// Distinct records shown, and the most times one record was shown.
    pub records_shown: u64,
    pub most_repeats: u64,
    /// Old output trims and compactions.
    pub trims: u64,
    pub compactions: u64,
    /// How the run and each executor run ended, by label.
    pub run_end: Option<String>,
    pub executor_ends: BTreeMap<String, u64>,
    pub tools: BTreeMap<String, ToolAudit>,
    pub disk_warnings: u64,
}

fn n(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// Reads a run's events, an executor's wrapped events included.
pub fn audit(events: &[Event]) -> Audit {
    let mut audit = Audit::default();
    let mut shown: BTreeMap<u64, u64> = BTreeMap::new();
    for event in events {
        let (kind, data, executor) = if event.kind == EventKind::Executor {
            let kind = serde_json::from_value::<EventKind>(event.data["kind"].clone()).ok();
            match kind {
                Some(kind) => (kind, &event.data["data"], true),
                None => continue,
            }
        } else {
            (event.kind, &event.data, false)
        };
        let role = if executor {
            &mut audit.executors
        } else {
            &mut audit.planner
        };
        match kind {
            EventKind::ModelMessage => {
                role.calls += 1;
                let usage = &data["usage"];
                let prompt = n(usage, "prompt_tokens");
                role.prompt_tokens += prompt;
                role.cached_tokens += n(usage, "cached_tokens");
                role.completion_tokens += n(usage, "completion_tokens");
                role.largest_prompt = role.largest_prompt.max(prompt);
                if data["tool_calls"].as_array().is_none_or(Vec::is_empty) {
                    role.idle_replies += 1;
                }
            }
            EventKind::UserMessage => {
                let text = data["text"].as_str().unwrap_or("");
                if text.starts_with("Memory briefing") {
                    audit.briefings += 1;
                    audit.briefing_chars += text.chars().count() as u64;
                }
            }
            EventKind::Memory => match data["action"].as_str() {
                Some("briefing") => {
                    for id in data["records"].as_array().into_iter().flatten() {
                        if let Some(id) = id.as_u64() {
                            *shown.entry(id).or_default() += 1;
                        }
                    }
                }
                Some("output_trimmed") => audit.trims += 1,
                Some("disk_budget") => audit.disk_warnings += 1,
                _ => {}
            },
            EventKind::Compaction => audit.compactions += 1,
            EventKind::ToolResult => {
                let name = data["name"].as_str().unwrap_or("?").to_string();
                let tool = audit.tools.entry(name).or_default();
                tool.calls += 1;
                tool.chars += data["content"].as_str().map_or(0, |c| c.chars().count()) as u64;
            }
            EventKind::RunEnded => {
                let end = data["end"].as_str().unwrap_or("?").to_string();
                if executor {
                    *audit.executor_ends.entry(end).or_default() += 1;
                } else {
                    audit.run_end = Some(end);
                }
            }
            _ => {}
        }
    }
    audit.records_shown = shown.len() as u64;
    audit.most_repeats = shown.values().copied().max().unwrap_or(0);
    audit
}

fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Audit {
    /// The audit as plain text for a terminal.
    pub fn render(&self) -> String {
        let mut out = String::new();
        let role = |out: &mut String, name: &str, r: &RoleAudit| {
            if r.calls == 0 {
                return;
            }
            out.push_str(&format!(
                "{name}: {} calls, {} input tokens ({}% from cache), {} output, largest prompt {}, {} replies with no tool call ({}%)\n",
                thousands(r.calls),
                thousands(r.prompt_tokens),
                r.cache_percent(),
                thousands(r.completion_tokens),
                thousands(r.largest_prompt),
                r.idle_replies,
                (r.idle_replies * 100).checked_div(r.calls).unwrap_or(0),
            ));
        };
        role(&mut out, "planner", &self.planner);
        role(&mut out, "executors", &self.executors);
        out.push_str(&format!(
            "memory: {} briefings, {} characters, {} distinct records, shown at most {} times each\n",
            self.briefings,
            thousands(self.briefing_chars),
            self.records_shown,
            self.most_repeats
        ));
        out.push_str(&format!(
            "context: {} trims of old output, {} compactions\n",
            self.trims, self.compactions
        ));
        if let Some(end) = &self.run_end {
            out.push_str(&format!("run ended: {end}\n"));
        }
        if !self.executor_ends.is_empty() {
            let ends: Vec<String> = self
                .executor_ends
                .iter()
                .map(|(end, count)| format!("{end} {count}"))
                .collect();
            out.push_str(&format!("executor runs: {}\n", ends.join(", ")));
        }
        if self.disk_warnings > 0 {
            out.push_str(&format!(
                "disk budget: reached {} times\n",
                self.disk_warnings
            ));
        }
        let mut tools: Vec<(&String, &ToolAudit)> = self.tools.iter().collect();
        tools.sort_by_key(|(_, tool)| std::cmp::Reverse(tool.chars));
        if !tools.is_empty() {
            out.push_str("tool output sent to the model, most first:\n");
            for (name, tool) in tools.iter().take(10) {
                out.push_str(&format!(
                    "  {name}: {} calls, {} characters, {} on average\n",
                    tool.calls,
                    thousands(tool.chars),
                    thousands(tool.chars.checked_div(tool.calls).unwrap_or(0))
                ));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(seq: u64, kind: EventKind, data: Value) -> Event {
        Event {
            seq,
            at_ms: 0,
            kind,
            data,
        }
    }

    fn wrapped(seq: u64, kind: &str, data: Value) -> Event {
        event(
            seq,
            EventKind::Executor,
            json!({"executor": 1, "kind": kind, "data": data}),
        )
    }

    #[test]
    fn the_audit_splits_roles_and_counts_what_wastes_tokens() {
        let usage = |p: u64, c: u64| json!({"prompt_tokens": p, "cached_tokens": c, "completion_tokens": 10});
        let events = vec![
            event(
                0,
                EventKind::ModelMessage,
                json!({"usage": usage(1000, 900), "tool_calls": [{"name": "delegate"}]}),
            ),
            event(
                1,
                EventKind::ModelMessage,
                json!({"usage": usage(2000, 1000), "tool_calls": []}),
            ),
            event(
                2,
                EventKind::UserMessage,
                json!({"text": "Memory briefing for `x`:\n- a"}),
            ),
            event(
                3,
                EventKind::Memory,
                json!({"action": "briefing", "records": [5, 6]}),
            ),
            event(
                4,
                EventKind::Memory,
                json!({"action": "briefing", "records": [5]}),
            ),
            event(5, EventKind::Memory, json!({"action": "output_trimmed"})),
            wrapped(
                6,
                "model_message",
                json!({"usage": usage(500, 0), "tool_calls": [{"name": "shell"}]}),
            ),
            wrapped(
                7,
                "tool_result",
                json!({"name": "shell", "content": "x".repeat(300)}),
            ),
            event(
                8,
                EventKind::ToolResult,
                json!({"name": "read_file", "content": "y".repeat(50)}),
            ),
            wrapped(9, "run_ended", json!({"end": "step_budget"})),
            event(10, EventKind::RunEnded, json!({"end": "verified"})),
        ];
        let a = audit(&events);
        assert_eq!(a.planner.calls, 2);
        assert_eq!(a.planner.idle_replies, 1);
        assert_eq!(a.planner.cache_percent(), 63);
        assert_eq!(a.planner.largest_prompt, 2000);
        assert_eq!(a.executors.calls, 1);
        assert_eq!(a.briefings, 1);
        assert_eq!(a.records_shown, 2);
        assert_eq!(a.most_repeats, 2);
        assert_eq!(a.trims, 1);
        assert_eq!(a.tools["shell"].chars, 300);
        assert_eq!(a.executor_ends["step_budget"], 1);
        assert_eq!(a.run_end.as_deref(), Some("verified"));
        let text = a.render();
        assert!(
            text.contains("planner: 2 calls, 3,000 input tokens (63% from cache)"),
            "{text}"
        );
        assert!(text.contains("executor runs: step_budget 1"), "{text}");
        assert!(text.find("shell").unwrap() < text.find("read_file").unwrap());
    }
}
