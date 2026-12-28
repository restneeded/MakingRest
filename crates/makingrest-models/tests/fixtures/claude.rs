//! Stands in for the `claude` command in tests. A test copies it into a folder of its own
//! and puts there what it should say:
//!
//! - `turns.json`: what to answer, one entry for each message it is sent, over all the
//!   processes started from that folder.
//! - `no_effort`: when it is there, `--effort` is an option it does not know.
//! - `auth.json`: what `claude auth status` prints. Without it, it prints nothing useful.
//!
//! It writes what it was started with and sent to `log.jsonl` in the same folder.

use serde_json::{Value, json};
use std::fs::OpenOptions;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Variables that pick the account. Only which of them are set is written down.
const ACCOUNT_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];

fn log(dir: &Path, entry: Value) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("log.jsonl"))
        .unwrap();
    writeln!(file, "{entry}").unwrap();
}

fn say(event: Value) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{event}").unwrap();
    out.flush().unwrap();
}

/// The next entry of `turns.json`.
fn next_turn(dir: &Path) -> Value {
    let turns: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("turns.json")).unwrap()).unwrap();
    let counter = dir.join("taken");
    let taken: usize = std::fs::read_to_string(&counter)
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    std::fs::write(&counter, (taken + 1).to_string()).unwrap();
    turns
        .get(taken)
        .cloned()
        .unwrap_or_else(|| json!({"say": "{\"text\": \"no more turns\", \"tool_calls\": []}"}))
}

/// Shows it is running by making `beat` longer, until it is killed.
fn beat(dir: &Path) -> ! {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("beat"))
        .unwrap();
    loop {
        file.write_all(b".").unwrap();
        file.flush().unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn main() {
    let exe = std::env::current_exe().unwrap();
    let dir: PathBuf = exe.parent().unwrap().to_path_buf();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") => return println!("2.1.358 (Claude Code)"),
        Some("auth") => {
            match std::fs::read_to_string(dir.join("auth.json")) {
                Ok(text) => println!("{text}"),
                Err(_) => std::process::exit(1),
            }
            return;
        }
        Some("beat") => beat(&dir),
        _ => {}
    }

    let after = |flag: &str| {
        let at = args.iter().position(|a| a == flag)?;
        args.get(at + 1).cloned()
    };
    let model = after("--model").unwrap_or_default();
    log(
        &dir,
        json!({
            "started": args,
            "cwd": std::env::current_dir().unwrap(),
            "system": after("--system-prompt-file").and_then(|p| std::fs::read_to_string(p).ok()),
            "account_env": ACCOUNT_ENV.iter().filter(|n| std::env::var_os(n).is_some()).collect::<Vec<_>>(),
            "output_limit": std::env::var("CLAUDE_CODE_MAX_OUTPUT_TOKENS").ok(),
            "thinking_limit": std::env::var("MAX_THINKING_TOKENS").ok(),
        }),
    );
    if dir.join("no_effort").exists() && args.iter().any(|a| a == "--effort") {
        eprintln!("error: unknown option '--effort'");
        std::process::exit(1);
    }

    let mut cost = 0.0;
    for line in std::io::stdin().lock().lines() {
        let sent: Value = serde_json::from_str(&line.unwrap()).unwrap();
        log(&dir, json!({"sent": sent["message"]["content"]}));
        let turn = next_turn(&dir);

        for line in turn["raw"].as_array().into_iter().flatten() {
            println!("{}", line.as_str().unwrap());
        }
        if let Some(code) = turn["exit"].as_i64() {
            eprintln!("{}", turn["stderr"].as_str().unwrap_or(""));
            std::process::exit(code as i32);
        }
        let mut init = json!({
            "type": "system", "subtype": "init", "model": model,
            "tools": [], "mcp_servers": [], "apiKeySource": "none",
        });
        for (key, value) in turn["init"].as_object().into_iter().flatten() {
            init[key] = value.clone();
        }
        say(init);
        if turn["hang"] == true {
            // Left running, for the test that ends the whole tree.
            #[allow(clippy::zombie_processes)]
            let _beat = std::process::Command::new(&exe)
                .arg("beat")
                .spawn()
                .unwrap();
            std::thread::sleep(Duration::from_secs(120));
        }
        if let Some(limit) = turn.get("limit") {
            say(json!({"type": "rate_limit_event", "rate_limit_info": limit}));
        }
        if let Some(failed) = turn.get("fail") {
            let mut result = json!({
                "type": "result", "subtype": "success", "is_error": true,
                "total_cost_usd": cost,
            });
            for (key, value) in failed.as_object().unwrap() {
                result[key] = value.clone();
            }
            say(result);
            continue;
        }

        let mut text = turn["say"].as_str().unwrap_or("");
        let mut stop = turn["stop_reason"].as_str().unwrap_or("end_turn");
        let stream = |event: Value| say(json!({"type": "stream_event", "event": event}));
        let usage = json!({"input_tokens": 1, "cache_read_input_tokens": 9, "output_tokens": 1});
        stream(json!({"type": "message_start", "message": {"usage": usage}}));
        if let Some(thinking) = turn["thinking"].as_str() {
            stream(json!({
                "type": "content_block_delta",
                "delta": {"type": "thinking_delta", "thinking": thinking},
            }));
        }
        let chars: Vec<char> = text.chars().collect();
        for piece in chars.chunks(5) {
            stream(json!({
                "type": "content_block_delta",
                "delta": {"type": "text_delta", "text": piece.iter().collect::<String>()},
            }));
        }
        stream(json!({
            "type": "message_delta", "delta": {"stop_reason": stop}, "usage": {"output_tokens": 5},
        }));
        if let Some(more) = turn["goes_on"].as_str() {
            // Claude Code asks for the rest by itself after a cut off reply.
            (text, stop) = (more, "end_turn");
            stream(json!({"type": "message_start"}));
            stream(json!({
                "type": "content_block_delta", "delta": {"type": "text_delta", "text": more},
            }));
            stream(json!({"type": "message_delta", "delta": {"stop_reason": stop}}));
        }
        cost += 0.01;
        say(json!({
            "type": "result", "subtype": "success", "is_error": false, "result": text,
            "stop_reason": stop, "total_cost_usd": cost,
            "usage": {
                "input_tokens": 10, "cache_creation_input_tokens": 20,
                "cache_read_input_tokens": 70, "output_tokens": 5,
            },
        }));
        if turn["then_exit"] == true {
            return;
        }
    }
}
