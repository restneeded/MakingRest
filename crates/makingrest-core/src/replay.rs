//! Rebuilding a run's conversation from its event log, for `makingrest resume`.
//!
//! Everything the supervisor puts in front of the model is logged as it happens: the goal
//! and runtime messages as `user_message`, model replies as `model_message`, tool results
//! as `tool_result`, and conversation resets as `compaction` with the new messages in
//! full. Replaying those events in order gives back the conversation the model had when
//! the process stopped, including the provider reasoning of the newest assistant turns.
//! Images attached to the goal are logged by label only, so they are
//! not sent again after a resume. Screenshots are logged as file paths (`image_files`)
//! and read back from disk, so the model sees the same pictures after a resume.

use crate::eventlog::{Event, EventKind};
use makingrest_models::{ContentPart, Message, Reasoning, Role, ToolCall};
use serde_json::Value;
use std::time::Duration;

/// Assistant turns, newest first, that keep their reasoning after a replay.
const REPLAY_KEEP_REASONING: usize = 2;

#[derive(Debug, Clone, PartialEq)]
pub struct Replayed {
    pub messages: Vec<Message>,
    /// Tool calls the model asked for whose result never reached the log. The process was
    /// killed while they ran, so their effect is unknown.
    pub interrupted: Vec<ToolCall>,
    /// Model replies in the log. A scripted model skips this many replies on resume.
    pub model_replies: u32,
    /// Highest step number seen, which is how many model calls the run has used.
    pub steps: u32,
    pub tool_calls: u32,
    /// Wall clock time spent in earlier sessions. Gaps between sessions do not count.
    pub elapsed: Duration,
    /// Sessions so far: 1 for the first run, plus one per resume.
    pub sessions: u32,
}

pub(crate) fn png_data_url(bytes: &[u8]) -> String {
    use base64::Engine;
    let mime = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF8") {
        "image/gif"
    } else if bytes.len() > 12 && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/png"
    };
    format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

fn text(data: &Value, key: &str) -> String {
    data.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// The calls of the latest assistant message with tool calls that have no result yet.
pub(crate) fn unanswered_calls(messages: &[Message]) -> Vec<&ToolCall> {
    let Some(index) = messages.iter().rposition(|m| !m.tool_calls.is_empty()) else {
        return Vec::new();
    };
    let answered: Vec<&str> = messages[index + 1..]
        .iter()
        .filter_map(|m| m.tool_call_id.as_deref())
        .collect();
    messages[index]
        .tool_calls
        .iter()
        .filter(|call| !answered.contains(&call.id.as_str()))
        .collect()
}

/// Drops the reasoning of all but the newest `REPLAY_KEEP_REASONING` assistant turns. A
/// turn that came without reasoning still counts as one.
fn drop_old_reasoning(messages: &mut [Message]) {
    for message in messages
        .iter_mut()
        .rev()
        .filter(|m| m.role == Role::Assistant)
        .skip(REPLAY_KEEP_REASONING)
    {
        message.reasoning = None;
    }
}

pub fn replay(events: &[Event], system: &Message) -> Replayed {
    let mut messages = vec![system.clone()];
    let mut model_replies = 0;
    let mut steps = 0;
    let mut tool_calls = 0;
    let mut sessions = 0;
    let mut elapsed_ms = 0u64;
    let mut session_start: Option<u64> = None;
    let mut last_at = 0u64;

    for event in events {
        // The person accepting a run is no part of a session, however long after it came.
        if event.data.get("accepted_by").is_some() {
            continue;
        }
        if let Some(step) = event.data.get("step").and_then(Value::as_u64) {
            steps = steps.max(step as u32);
        }
        match event.kind {
            EventKind::RunStarted | EventKind::RunResumed => {
                if let Some(start) = session_start {
                    elapsed_ms += last_at.saturating_sub(start);
                }
                session_start = Some(event.at_ms);
                sessions += 1;
            }
            EventKind::UserMessage => {
                let body = text(&event.data, "text");
                let files: Vec<&str> = event.data["image_files"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if files.is_empty() {
                    messages.push(Message::user(body));
                } else {
                    let mut message = Message::user(body);
                    for file in files {
                        message.content.push(match std::fs::read(file) {
                            Ok(bytes) => ContentPart::ImageUrl(png_data_url(&bytes)),
                            Err(_) => ContentPart::Text(format!("[screenshot {file} is missing]")),
                        });
                    }
                    messages.push(message);
                }
            }
            EventKind::ModelMessage => {
                model_replies += 1;
                let calls: Vec<ToolCall> = event.data["tool_calls"]
                    .as_array()
                    .map(|calls| {
                        calls
                            .iter()
                            .map(|c| ToolCall {
                                id: text(c, "id"),
                                name: text(c, "name"),
                                arguments: text(c, "arguments"),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let reply = text(&event.data, "text");
                let reply = (!reply.is_empty()).then_some(reply);
                let reasoning: Option<Reasoning> =
                    serde_json::from_value(event.data["reasoning"].clone()).unwrap_or(None);
                messages.push(Message::assistant(reply, calls).with_reasoning(reasoning));
            }
            EventKind::ToolResult => {
                tool_calls += 1;
                // Logs from before `ok` was written count as having worked.
                let ok = event.data["ok"].as_bool().unwrap_or(true);
                messages.push(Message::tool_outcome(
                    text(&event.data, "id"),
                    text(&event.data, "content"),
                    ok,
                ));
            }
            EventKind::Requirements if event.data["replied"] == true => model_replies += 1,
            EventKind::Compaction => {
                messages = vec![system.clone()];
                if let Some(list) = event.data["messages"].as_array() {
                    messages.extend(list.iter().filter_map(Value::as_str).map(Message::user));
                }
            }
            _ => {}
        }
        last_at = event.at_ms;
    }
    if let Some(start) = session_start {
        elapsed_ms += last_at.saturating_sub(start);
    }

    drop_old_reasoning(&mut messages);
    let interrupted = unanswered_calls(&messages).into_iter().cloned().collect();

    Replayed {
        messages,
        interrupted,
        model_replies,
        steps,
        tool_calls,
        elapsed: Duration::from_millis(elapsed_ms),
        sessions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(seq: u64, at_ms: u64, kind: EventKind, data: Value) -> Event {
        Event {
            seq,
            at_ms,
            kind,
            data,
        }
    }

    #[test]
    fn a_killed_run_replays_with_the_unanswered_call() {
        let events = vec![
            event(0, 1000, EventKind::RunStarted, json!({"goal": "g"})),
            event(
                1,
                1000,
                EventKind::UserMessage,
                json!({"from": "user", "text": "Goal: g"}),
            ),
            event(
                2,
                1100,
                EventKind::ModelMessage,
                json!({"step": 1, "text": "", "tool_calls": [
                    {"id": "a", "name": "read_file", "arguments": "{\"path\":\"x\"}"}
                ]}),
            ),
            event(3, 1150, EventKind::ToolCall, json!({"step": 1, "id": "a"})),
            event(
                4,
                1200,
                EventKind::ToolResult,
                json!({"step": 1, "id": "a", "content": "hello"}),
            ),
            event(
                5,
                1300,
                EventKind::ModelMessage,
                json!({"step": 2, "text": "next", "tool_calls": [
                    {"id": "b", "name": "shell", "arguments": "{\"command\":\"sleep 3\"}"}
                ]}),
            ),
            event(6, 1400, EventKind::ToolCall, json!({"step": 2, "id": "b"})),
        ];
        let system = Message::system("sys");
        let r = replay(&events, &system);
        assert_eq!(r.messages.len(), 5);
        assert_eq!(r.messages[1].text(), "Goal: g");
        assert_eq!(r.messages[2].role, Role::Assistant);
        assert_eq!(r.messages[3].tool_call_id.as_deref(), Some("a"));
        // A result logged without `ok` counts as having worked.
        assert!(!r.messages[3].is_error);
        assert_eq!(r.interrupted.len(), 1);
        assert_eq!(r.interrupted[0].id, "b");
        assert_eq!(r.model_replies, 2);
        assert_eq!(r.steps, 2);
        assert_eq!(r.tool_calls, 1);
        assert_eq!(r.elapsed, Duration::from_millis(400));
        assert_eq!(r.sessions, 1);
    }

    #[test]
    fn a_failed_call_replays_as_an_error() {
        let events = vec![
            event(0, 0, EventKind::RunStarted, json!({})),
            event(
                1,
                0,
                EventKind::ModelMessage,
                json!({"step": 1, "text": "", "tool_calls": [{"id": "a", "name": "shell", "arguments": "{}"}]}),
            ),
            event(
                2,
                0,
                EventKind::ToolResult,
                json!({"step": 1, "id": "a", "ok": false, "content": "exit 1"}),
            ),
        ];
        let r = replay(&events, &Message::system("sys"));
        assert!(r.messages[2].is_error);
    }

    fn reply(seq: u64, reasoning: Option<&str>) -> Event {
        event(
            seq,
            0,
            EventKind::ModelMessage,
            json!({
                "step": seq,
                "text": format!("reply {seq}"),
                "tool_calls": [],
                "reasoning": reasoning.map(|t| json!({"format": "openai_compat", "text": t})),
            }),
        )
    }

    fn reasoning_texts(messages: &[Message]) -> Vec<Option<&str>> {
        messages
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .map(|m| m.reasoning.as_ref().and_then(|r| r.text.as_deref()))
            .collect()
    }

    #[test]
    fn only_the_newest_two_assistant_turns_keep_their_reasoning() {
        let system = Message::system("sys");
        let events = vec![
            reply(1, Some("one")),
            reply(2, Some("two")),
            event(3, 0, EventKind::UserMessage, json!({"text": "go on"})),
            reply(4, Some("four")),
        ];
        let r = replay(&events, &system);
        assert_eq!(
            reasoning_texts(&r.messages),
            [None, Some("two"), Some("four")]
        );

        // A turn without reasoning counts, so an older one does not keep its own instead.
        let events = vec![
            reply(1, Some("one")),
            reply(2, Some("two")),
            reply(3, None),
            reply(4, Some("four")),
        ];
        let r = replay(&events, &system);
        assert_eq!(
            reasoning_texts(&r.messages),
            [None, None, None, Some("four")]
        );
    }

    #[test]
    fn reasoning_is_counted_from_after_a_compaction() {
        let events = vec![
            reply(1, Some("one")),
            event(2, 0, EventKind::Compaction, json!({"messages": ["brief"]})),
            reply(3, Some("three")),
            reply(4, Some("four")),
            reply(5, Some("five")),
        ];
        let r = replay(&events, &Message::system("sys"));
        assert_eq!(
            reasoning_texts(&r.messages),
            [None, Some("four"), Some("five")]
        );
    }

    #[test]
    fn compaction_resets_and_sessions_add_up() {
        let events = vec![
            event(0, 0, EventKind::RunStarted, json!({})),
            event(1, 0, EventKind::UserMessage, json!({"text": "Goal: g"})),
            event(
                2,
                500,
                EventKind::Compaction,
                json!({"messages": ["Goal: g, compacted", "briefing"]}),
            ),
            event(3, 1000, EventKind::RunEnded, json!({})),
            event(4, 50_000, EventKind::RunResumed, json!({})),
            event(
                5,
                50_250,
                EventKind::UserMessage,
                json!({"text": "resumed"}),
            ),
        ];
        let r = replay(&events, &Message::system("sys"));
        let texts: Vec<String> = r.messages.iter().map(Message::text).collect();
        assert_eq!(texts, ["sys", "Goal: g, compacted", "briefing", "resumed"]);
        assert!(r.interrupted.is_empty());
        assert_eq!(r.elapsed, Duration::from_millis(1250));
        assert_eq!(r.sessions, 2);
    }
}
