//! One line summaries of events, used while a run goes and by `makingrest log`.

use makingrest_core::{Event, EventKind};
use serde_json::Value;

/// Collapses whitespace and cuts text to `max` characters.
pub fn shorten(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max).collect();
        format!("{cut}...")
    }
}

fn str_field<'a>(data: &'a Value, key: &str) -> &'a str {
    data.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `has_executors` says whether the run handed work out. Its end counts only the planner's own
/// tool calls, so it then says whose they are.
pub fn line(event: &Event, has_executors: bool) -> String {
    let d = &event.data;
    let body = match event.kind {
        EventKind::RunStarted => format!(
            "run started: model {}, workdir {}, goal: {}",
            str_field(d, "model"),
            str_field(d, "workdir"),
            shorten(str_field(d, "goal"), 200)
        ),
        EventKind::UserMessage => {
            // A message the person typed while the run was going shows what they typed.
            if let Some(said) = d["say"].as_str() {
                return format!("person says: {}", shorten(said, 200));
            }
            format!(
                "{}: {}",
                str_field(d, "from"),
                shorten(str_field(d, "text"), 200)
            )
        }
        EventKind::ModelMessage => {
            let names: Vec<&str> = d["tool_calls"]
                .as_array()
                .map(|calls| calls.iter().filter_map(|c| c["name"].as_str()).collect())
                .unwrap_or_default();
            let text = shorten(str_field(d, "text"), 200);
            let mut out = format!("model, step {}", d["step"]);
            if !text.is_empty() {
                out.push_str(&format!(": {text}"));
            }
            if !names.is_empty() {
                out.push_str(&format!(" [calls {}]", names.join(", ")));
            }
            if d["reasoning"].is_object() {
                out.push_str(" [with reasoning]");
            }
            out
        }
        EventKind::ToolCall => format!(
            "  call {} {}",
            str_field(d, "name"),
            shorten(str_field(d, "arguments"), 200)
        ),
        EventKind::ToolResult => format!(
            "  {} {}: {}",
            if d["ok"] == true { "ok" } else { "error" },
            str_field(d, "name"),
            shorten(str_field(d, "content"), 300)
        ),
        EventKind::ModelError => format!(
            "model error (attempt {}{}): {}",
            d["attempt"],
            match (d["retrying"] == true, d["wait_ms"].as_u64()) {
                (true, Some(ms)) => format!(", retrying in {:.1}s", ms as f64 / 1000.0),
                (true, None) => ", retrying".to_string(),
                (false, _) => String::new(),
            },
            shorten(str_field(d, "message"), 300)
        ),
        EventKind::RunEnded => {
            let detail = shorten(str_field(d, "detail"), 200);
            let mut out = format!(
                "run ended: {} after {} steps and {} tool calls{}",
                makingrest_core::usage::end_label(str_field(d, "end")),
                d["steps"],
                d["tool_calls"],
                if has_executors { " by the planner" } else { "" }
            );
            if !detail.is_empty() {
                out.push_str(&format!(". {detail}"));
            }
            out
        }
        EventKind::RunResumed => format!(
            "run resumed: session {}, model {}, after {} steps, {} interrupted calls",
            d["session"],
            str_field(d, "model"),
            d["steps"],
            d["interrupted"].as_array().map_or(0, Vec::len)
        ),
        EventKind::Verification => {
            let result = if d["already_passing"] == true {
                "passes, but did before the work, so it shows nothing".to_string()
            } else if d["passed"] == true {
                "passed".to_string()
            } else if d["trigger"] == "start" {
                // Before the first step a check is meant to fail.
                "not passing yet, as expected before the work".to_string()
            } else if d["visual"].is_object() {
                format!("FAILED ({})", shorten(str_field(d, "output"), 160))
            } else if d["timed_out"] == true {
                "FAILED (timed out)".to_string()
            } else {
                format!("FAILED (exit code {})", d["exit_code"])
            };
            format!(
                "check #{} ({}): {result}: {}",
                d["task"],
                str_field(d, "trigger"),
                shorten(str_field(d, "check"), 120)
            )
        }
        EventKind::CheckUpdated => format!(
            "check #{} changed ({}): {} -> {}. Why: {}",
            d["task"],
            str_field(d, "problem"),
            shorten(str_field(&d["old"], "command"), 120),
            shorten(str_field(&d["new"], "command"), 120),
            shorten(str_field(d, "reason"), 200)
        ),
        EventKind::Checkpoint => {
            let mut out = match d["task"].as_u64() {
                Some(task) => format!("checkpoint {} after check #{task}", d["checkpoint"]),
                None => format!("checkpoint {} at the start", d["checkpoint"]),
            };
            if let Some(commit) = d["git_commit"].as_str() {
                out.push_str(&format!(
                    ", git {}",
                    shorten(commit, 10).trim_end_matches('.')
                ));
            }
            if let Some(error) = d["git_error"].as_str() {
                out.push_str(&format!(", git skipped: {}", shorten(error, 120)));
            }
            out
        }
        EventKind::Memory => {
            let mut out = format!("memory: {}", str_field(d, "action").replace('_', " "));
            if let Some(record) = d["record"].as_u64() {
                out.push_str(&format!(" #{record}"));
            }
            if let Some(records) = d["records"].as_array() {
                let ids: Vec<String> = records.iter().map(|r| format!("#{r}")).collect();
                out.push_str(&format!(" {}", ids.join(" ")));
            }
            let context = str_field(d, "context");
            if !context.is_empty() {
                out.push_str(&format!(" ({})", shorten(context, 120)));
            }
            out
        }
        EventKind::Stuck => format!(
            "stuck, rung {} {}: {}. {}",
            d["rung_number"],
            str_field(d, "rung").replace('_', " "),
            str_field(d, "description"),
            shorten(str_field(d, "detail"), 200)
        ),
        EventKind::Desktop => {
            let state = if d["stopped"] == true {
                "STOPPED".to_string()
            } else if d["refused"] == true {
                format!("REFUSED ({})", shorten(str_field(d, "reason"), 200))
            } else if d["ok"] == true {
                match d["screen_changed"].as_bool() {
                    Some(false) => "done, screen unchanged".to_string(),
                    _ => "done".to_string(),
                }
            } else {
                "failed".to_string()
            };
            format!("desktop {}: {state}", str_field(d, "tool"))
        }
        EventKind::Settings => match d["error"].as_str() {
            Some(error) => format!(
                "executor not changed to {}: {}",
                str_field(d, "executor"),
                shorten(error, 160)
            ),
            None => format!("executor changed to {}", str_field(d, "model")),
        },
        EventKind::Compaction => format!(
            "context reset ({}): about {} tokens down to {}",
            str_field(d, "reason").replace('_', " "),
            d["before_tokens"],
            d["after_tokens"]
        ),
        EventKind::Plan => {
            let steps: Vec<String> = d["steps"]
                .as_array()
                .map(|steps| {
                    steps
                        .iter()
                        .enumerate()
                        .map(|(i, s)| {
                            format!(
                                "{}. {} [{}]",
                                i + 1,
                                shorten(str_field(s, "title"), 60),
                                str_field(s, "status")
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            format!("plan ({}): {}", str_field(d, "why"), steps.join("; "))
        }
        EventKind::Requirements => {
            let items = d["items"].as_array().map_or(&[][..], Vec::as_slice);
            match str_field(d, "action") {
                "derived" => format!(
                    "read {} requirements from the goal",
                    d["requirements"].as_array().map_or(0, Vec::len)
                ),
                "accepted" => format!(
                    "the person accepted the run, with {} requirements unproven",
                    items.len()
                ),
                _ => {
                    let open: Vec<String> = items
                        .iter()
                        .filter(|i| i["status"] == "open")
                        .map(|i| format!("#{} {}", i["id"], shorten(str_field(i, "note"), 80)))
                        .collect();
                    let mut out = format!(
                        "finish audit ({}): {} of {} requirements shown",
                        str_field(d, "trigger"),
                        items.len() - open.len(),
                        items.len()
                    );
                    if !open.is_empty() {
                        out.push_str(&format!(". Open: {}", open.join("; ")));
                    }
                    out
                }
            }
        }
        EventKind::Advice => {
            let asked = match d["question"].as_str() {
                Some(question) => format!("asked \"{}\"", shorten(question, 80)),
                None => str_field(d, "why").to_string(),
            };
            match d["error"].as_str() {
                Some(error) => format!("planner advice ({asked}): failed: {}", shorten(error, 120)),
                None => format!(
                    "planner advice ({asked}): {}",
                    shorten(str_field(d, "answer"), 160)
                ),
            }
        }
        EventKind::Executor => match makingrest_core::delegate::unwrap(event) {
            Some((number, inner)) => {
                // An executor's own end counts its own calls.
                let text = line(&inner, false);
                let text = text
                    .split_once("] ")
                    .map_or(text.as_str(), |(_, rest)| rest);
                format!("  executor {number} | {text}")
            }
            None => "executor event".to_string(),
        },
    };
    format!("[{:>3}] {body}", event.seq)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shorten_flattens_and_cuts() {
        assert_eq!(shorten("a\n  b\tc", 10), "a b c");
        assert_eq!(shorten("abcdefghij", 4), "abcd...");
    }

    #[test]
    fn lines_name_the_tool_and_outcome() {
        let event = Event {
            seq: 4,
            at_ms: 0,
            kind: EventKind::ToolResult,
            data: json!({"name": "write_file", "ok": true, "content": "wrote 5 bytes to hello.txt"}),
        };
        assert_eq!(
            line(&event, false),
            "[  4]   ok write_file: wrote 5 bytes to hello.txt"
        );
    }

    #[test]
    fn an_ended_run_says_why_in_plain_words() {
        let ended = |data| Event {
            seq: 5,
            at_ms: 0,
            kind: EventKind::RunEnded,
            data,
        };
        assert_eq!(
            line(
                &ended(
                    json!({"end": "step_budget", "detail": null, "steps": 50, "tool_calls": 61})
                ),
                false
            ),
            "[  5] run ended: step limit reached after 50 steps and 61 tool calls"
        );
        assert_eq!(
            line(
                &ended(
                    json!({"end": "needs_review", "detail": "no checks", "steps": 3, "tool_calls": 2})
                ),
                false
            ),
            "[  5] run ended: needs review after 3 steps and 2 tool calls. no checks"
        );
    }

    #[test]
    fn the_end_of_a_run_with_executors_counts_only_the_planners_calls() {
        let event = |kind, data| Event {
            seq: 5,
            at_ms: 0,
            kind,
            data,
        };
        let end =
            json!({"end": "needs_review", "detail": "no checks", "steps": 5, "tool_calls": 6});
        assert_eq!(
            line(&event(EventKind::RunEnded, end.clone()), true),
            "[  5] run ended: needs review after 5 steps and 6 tool calls by the planner. no checks"
        );
        // An executor's end counts its own.
        let inner = json!({"executor": 1, "kind": "run_ended", "data": end});
        assert_eq!(
            line(&event(EventKind::Executor, inner), true),
            "[  5]   executor 1 | run ended: needs review after 5 steps and 6 tool calls. no checks"
        );
    }

    #[test]
    fn the_requirement_ledger_reads_plainly() {
        let event = |data| Event {
            seq: 5,
            at_ms: 0,
            kind: EventKind::Requirements,
            data,
        };
        assert_eq!(
            line(
                &event(json!({"action": "audit", "trigger": "claim", "items": [
                    {"id": 1, "status": "met", "note": "C1"},
                    {"id": 2, "status": "open", "note": "never tried"},
                ]})),
                false
            ),
            "[  5] finish audit (claim): 1 of 2 requirements shown. Open: #2 never tried"
        );
        assert_eq!(
            line(
                &event(json!({"action": "accepted", "items": [{"id": 2, "status": "accepted"}]})),
                false
            ),
            "[  5] the person accepted the run, with 1 requirements unproven"
        );
    }

    #[test]
    fn a_changed_check_reads_as_what_it_was_and_is_and_why() {
        let changed = Event {
            seq: 7,
            at_ms: 0,
            kind: EventKind::CheckUpdated,
            data: json!({"task": 2, "problem": "stale", "reason": "renamed",
                "old": {"kind": "command", "command": "cargo test a", "expect_exit": 0},
                "new": {"kind": "command", "command": "cargo test b", "expect_exit": 0}}),
        };
        assert_eq!(
            line(&changed, false),
            "[  7] check #2 changed (stale): cargo test a -> cargo test b. Why: renamed"
        );
    }

    #[test]
    fn checks_and_memory_read_plainly() {
        let check = Event {
            seq: 9,
            at_ms: 0,
            kind: EventKind::Verification,
            data: json!({"task": 1, "trigger": "claim", "check": "cargo test", "passed": false, "exit_code": 101}),
        };
        assert_eq!(
            line(&check, false),
            "[  9] check #1 (claim): FAILED (exit code 101): cargo test"
        );
        let memory = Event {
            seq: 10,
            at_ms: 0,
            kind: EventKind::Memory,
            data: json!({"action": "failure_recorded", "record": 3, "context": "verify #1: cargo test"}),
        };
        assert_eq!(
            line(&memory, false),
            "[ 10] memory: failure recorded #3 (verify #1: cargo test)"
        );
        let refused = Event {
            seq: 11,
            at_ms: 0,
            kind: EventKind::Desktop,
            data: json!({"tool": "click", "action": "click {\"x\":5}", "ok": false, "refused": true, "reason": "the point is outside the approved windows"}),
        };
        assert_eq!(
            line(&refused, false),
            "[ 11] desktop click: REFUSED (the point is outside the approved windows)"
        );
    }
}
