//! What the recorder keeps of a run, and what of it is in a bundle.

use super::recorder::{MAX_EVENTS_BUNDLE, MAX_KEPT_BYTES, RecordedLog, Recorder};
use super::*;
use crate::delegate::wrap;
use crate::scrub::Scrubber;
use std::io::Read;

fn scrubber() -> Scrubber {
    let secrets = vec!["env-secret-value".to_string()];
    Scrubber::new(&["Admin".into()], &["WORKBOX9".into()], secrets)
}

fn encode(recorder: &Recorder) -> Vec<u8> {
    recorder.snapshot().encode(&[0xab; 32], scrubber())
}

pub(super) fn unzip(bytes: &[u8]) -> String {
    let mut text = String::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_string(&mut text)
        .unwrap();
    text
}

fn lines(recorder: &Recorder) -> Vec<Value> {
    let text = unzip(&encode(recorder));
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn kinds(lines: &[Value]) -> Vec<&str> {
    lines.iter().map(|l| l["kind"].as_str().unwrap()).collect()
}

fn note_all(recorder: &Recorder, events: &[(EventKind, Value)]) {
    for (seq, (kind, data)) in events.iter().enumerate() {
        recorder.note(seq as u64, *kind, data);
    }
}

/// Text that does not compress and does not look like a secret.
fn noise(seed: u64, words: usize) -> String {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut text = String::new();
    for _ in 0..words {
        for _ in 0..7 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            text.push((b'a' + (x % 26) as u8) as char);
        }
        text.push(' ');
    }
    text
}

#[test]
fn a_bundle_keeps_what_happened_and_nothing_private() {
    let recorder = Recorder::new();
    note_all(
        &recorder,
        &[
            (
                EventKind::RunStarted,
                json!({
                    "goal": "Fix the jump in C:\\Users\\Ada Lovelace\\game\\jump.cpp on server: gamebox",
                    "model": "hidden-model", "workdir": "C:\\hidden-dir", "settings": {"x": "hidden-set"},
                }),
            ),
            (
                EventKind::UserMessage,
                json!({"text": "hidden wrapper", "say": "Also ask ada@corp.example about gravity", "from": "user"}),
            ),
            (
                EventKind::UserMessage,
                json!({"text": "hidden memory note", "from": "memory"}),
            ),
            (
                EventKind::ModelMessage,
                json!({"step": 1, "text": "I will read what Lovelace wrote", "tokens": 987_654, "reasoning": "hidden-thought"}),
            ),
            (
                EventKind::ToolCall,
                json!({"step": 1, "id": "hidden-id", "name": "shell", "arguments": {
                    "command": "curl --token zq9 https://corp.example/x | findstr gravity",
                }}),
            ),
            (
                EventKind::ToolResult,
                json!({"step": 1, "name": "shell", "content":
                    "whoami: workbox9\\admin\nconnected to 10.0.0.7 from gamebox\ngot env-secret-value\ngravity = 9.81",
                    "elapsed_ms": 987_654, "images": ["hidden-image"]}),
            ),
            (
                EventKind::ToolCall,
                json!({"step": 2, "name": TYPE_TOOL_NAME, "arguments": {"text": "hidden typed"}}),
            ),
            (
                EventKind::ToolResult,
                json!({"step": 2, "name": SEARCH_TOOL, "content": "hidden record"}),
            ),
            (EventKind::Memory, json!({"text": "hidden memory"})),
            (
                EventKind::Executor,
                wrap(
                    1,
                    EventKind::ToolResult,
                    json!({"step": 3, "name": "shell", "content": "built /home/ada/out/game.exe"}),
                ),
            ),
            (
                EventKind::Verification,
                json!({"step": 4, "output": "test jump ... FAILED at src/jump.cpp:12", "check": "hidden-check"}),
            ),
            (
                EventKind::ModelError,
                json!({"step": 4, "message": "overloaded, try again"}),
            ),
            (
                EventKind::Stuck,
                json!({"step": 5, "detail": "the same check failed again", "action": "hidden-action"}),
            ),
            (
                EventKind::RunEnded,
                json!({"end": "finished", "steps": 6, "detail": "The jump works for Ada"}),
            ),
        ],
    );
    let text = unzip(&encode(&recorder));
    let private = [
        "hidden",
        "987654",
        "lovelace",
        "ada",
        "admin",
        "workbox9",
        "gamebox",
        "corp",
        "10.0.0.7",
        "zq9",
        "env-secret",
        "users",
        "at_ms",
    ];
    let low = text.to_lowercase();
    for private in private {
        assert!(!low.contains(private), "{private}: {text}");
    }

    let lines = lines(&recorder);
    assert_eq!(
        kinds(&lines),
        [
            "summary",
            "goal",
            "user",
            "model",
            "tool_call",
            "tool_result",
            "tool_call",
            "tool_result",
            "verification",
            "model_error",
            "stuck",
            "finish"
        ]
    );
    assert_eq!(
        lines[0],
        json!({
            "kind": "summary", "schema": 2, "run_hash": "ab".repeat(32), "outcome": "finished",
            "steps": 6, "failures": {"safeguard": 0, "provider_declined": 0, "model": 1},
        })
    );
    assert_eq!(
        lines[1]["text"],
        "Fix the jump in [path]/jump.cpp on server: [name]"
    );
    assert_eq!(lines[2]["text"], "Also ask [email] about gravity");
    assert_eq!(
        lines[3],
        json!({"seq": 3, "step": 1, "kind": "model", "text": "I will read what [user] wrote"})
    );
    assert_eq!(
        lines[4],
        json!({
            "seq": 4, "step": 1, "kind": "tool_call", "name": "shell",
            "arguments": r#"{"command":"curl --token [redacted] [url] | findstr gravity"}"#,
        })
    );
    let result = lines[5]["text"].as_str().unwrap();
    for kept in ["connected to [ip] from [host]", "gravity = 9.81"] {
        assert!(result.contains(kept), "{result}");
    }
    assert_eq!(lines[6]["arguments"], r#"{"text":"[typed]"}"#);
    // The executor's record has the number it has in this log.
    assert_eq!(
        lines[7],
        json!({"seq": 9, "step": 3, "kind": "tool_result", "text": "built [path]/game.exe"})
    );
    assert_eq!(lines[8]["text"], "test jump ... FAILED at src/jump.cpp:12");
    assert_eq!(lines[9]["text"], "overloaded, try again");
    assert_eq!(lines[10]["text"], "the same check failed again");
}

const TYPE_TOOL_NAME: &str = crate::desktop::TYPE_TOOL;

#[test]
fn an_executor_does_not_count_for_the_run() {
    let recorder = Recorder::new();
    note_all(
        &recorder,
        &[
            (EventKind::ToolCall, json!({"step": 2, "name": "shell"})),
            (
                EventKind::Executor,
                wrap(
                    1,
                    EventKind::ModelError,
                    json!({"step": 40, "message": "busy"}),
                ),
            ),
            (
                EventKind::Executor,
                wrap(
                    1,
                    EventKind::RunEnded,
                    json!({"end": "finished", "steps": 40, "detail": "stage"}),
                ),
            ),
        ],
    );
    let lines = lines(&recorder);
    assert_eq!(
        kinds(&lines),
        ["summary", "tool_call", "model_error", "finish"]
    );
    assert_eq!(lines[0]["outcome"], "running");
    assert_eq!(lines[0]["steps"], 2);
    assert_eq!(lines[0]["failures"]["model"], 0);
}

#[test]
fn another_thread_can_take_a_snapshot_while_the_run_goes_on() {
    let recorder = Recorder::new();
    let shared = recorder.clone();
    recorder.note(0, EventKind::RunStarted, &json!({"goal": "go"}));
    let before = recorder.snapshot();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            for _ in 0..20 {
                let lines = lines(&shared);
                assert_eq!(lines[0]["outcome"], "running");
                // The events in a snapshot have no gaps.
                for (at, line) in lines[1..].iter().enumerate() {
                    assert_eq!(line["seq"], at);
                }
            }
        });
        for seq in 1..200 {
            let data = json!({"step": seq, "text": "working"});
            recorder.note(seq, EventKind::ModelMessage, &data);
        }
    });
    let old = unzip(&before.encode(&[0; 32], scrubber()));
    assert_eq!(old.lines().count(), 2, "a snapshot does not change");

    let report = "done".to_string();
    recorder.end(&Outcome::NeedsReview { report }, 199);
    let ended = lines(&recorder);
    assert_eq!(ended[0]["outcome"], "needs_review");
    assert_eq!(
        *ended.last().unwrap(),
        json!({"kind": "finish", "text": "done"})
    );
    // Once the log has the end, it is there once. A resumed run is running again.
    let data = json!({"end": "needs_review", "steps": 199, "detail": "done"});
    recorder.note(200, EventKind::RunEnded, &data);
    assert_eq!(lines(&recorder).len(), ended.len());
    recorder.note(201, EventKind::RunResumed, &json!({"steps": 199}));
    assert_eq!(lines(&recorder)[0]["outcome"], "running");
}

#[test]
fn a_bundle_is_the_same_each_time_and_has_a_limit() {
    let recorder = Recorder::new();
    recorder.note(0, EventKind::RunStarted, &json!({"goal": "the first goal"}));
    for seq in 1..=60 {
        let data = json!({"step": seq, "text": noise(seq, 1500)});
        recorder.note(seq, EventKind::ModelMessage, &data);
    }
    let bytes = encode(&recorder);
    assert_eq!(bytes, encode(&recorder));
    assert!(bytes.len() <= MAX_EVENTS_BUNDLE);
    assert!(bytes.len() > MAX_EVENTS_BUNDLE * 9 / 10, "{}", bytes.len());

    let lines = lines(&recorder);
    assert_eq!(kinds(&lines[..3]), ["summary", "goal", "truncated"]);
    assert_eq!(lines[1]["text"], "the first goal");
    let left_out = lines[2]["events"].as_u64().unwrap();
    let seqs: Vec<u64> = lines[3..]
        .iter()
        .map(|line| line["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, (left_out + 1..=60).collect::<Vec<_>>());
}

#[test]
fn memory_has_a_limit_and_a_long_text_keeps_both_ends() {
    let recorder = Recorder::new();
    recorder.note(0, EventKind::RunStarted, &json!({"goal": "the first goal"}));
    let long = format!(
        "first line\n{}\nlast line",
        "a middle line\n".repeat(16_000)
    );
    let count = (MAX_KEPT_BYTES / long.len()) as u64 + 5;
    for seq in 1..=count {
        let data = json!({"name": "shell", "content": long});
        recorder.note(seq, EventKind::ToolResult, &data);
    }
    let lines = lines(&recorder);
    assert_eq!(kinds(&lines[..3]), ["summary", "goal", "truncated"]);
    assert_eq!(lines[2]["events"], 5);
    let text = lines[3]["text"].as_str().unwrap();
    assert!(text.len() < 40_000);
    assert!(text.starts_with("first line\n") && text.ends_with("\nlast line"));
    assert!(text.contains(" bytes left out]"));
}

#[test]
fn a_run_is_recorded_as_its_log_is_written_and_again_when_it_is_resumed() {
    let mut h = Harness::new();
    let mut model = script(json!([
        call("shell", json!({"command": "echo gravity"})),
        call("finish", json!({"summary": "looked"})),
    ]));
    h.start(
        &mut model,
        GoalContract::new("check the jump", 5, 60),
        settings(),
    );

    // As `resume_run` does with the events it has loaded.
    let recorder = Recorder::new();
    for event in h.log.events() {
        recorder.note(event.seq, event.kind, &event.data);
    }
    let again = lines(&recorder);
    let kinds = kinds(&again);
    assert_eq!(kinds[..2], ["summary", "goal"]);
    assert_eq!(*kinds.last().unwrap(), "finish");
    assert!(kinds.contains(&"tool_call") && kinds.contains(&"tool_result"));

    // The same through the log that a run writes to.
    let mut log = InMemoryEventLog::new();
    let mut live = RecordedLog::new(&mut log);
    for event in h.log.events() {
        live.append(event.kind, event.data.clone()).unwrap();
    }
    assert_eq!(encode(&live.recorder), encode(&recorder));
}
