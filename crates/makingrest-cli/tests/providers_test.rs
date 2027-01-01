//! End to end checks of model providers through the real binary, against a mock server on
//! localhost. No real API is ever called.

mod common;

use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::mpsc;
use std::thread;

const KEY_VARS: &[&str] = &[
    "OPENROUTER_API_KEY",
    "ORCAROUTER_API_KEY",
    "SILK_API_KEY",
    "VENICE_API_KEY",
    "UNCENSURED_API_KEY",
    "REFUSELESS_API_KEY",
    "AZURE_OPENAI_API_KEY",
    "XAI_API_KEY",
    "GROQ_API_KEY",
    "TOGETHER_API_KEY",
    "DEEPSEEK_API_KEY",
    "MISTRAL_API_KEY",
    "OLLAMA_API_KEY",
    "LMSTUDIO_API_KEY",
    "VLLM_API_KEY",
    "LLAMACPP_API_KEY",
    "OPENROUTER_BASE_URL",
    "OLLAMA_BASE_URL",
    "COMPAT_BASE_URL",
    "LAB_BASE_URL",
    "MAKINGREST_CONFIG",
    "MAKINGREST_HOME",
];

const TEST_KEY: &str = "mr-test-key-5f2a9c";

fn makingrest(args: &[&str], state: &Path, env: &[(&str, &str)]) -> Output {
    let mut args = args.to_vec();
    let external = args
        .windows(2)
        .find(|pair| pair[0] == "--mode")
        .is_none_or(|pair| pair[1] == "external");
    if args.first() == Some(&"run") && external {
        args.splice(1..1, ["--runtime-driver", "ironshield"]);
    }
    if args.first() == Some(&"run") {
        common::offline(state);
    }
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_makingrest"));
    cmd.args(args).arg("--state-dir").arg(state);
    for var in KEY_VARS {
        cmd.env_remove(var);
    }
    // Saved keys on the machine must not change what these tests see.
    cmd.env("MAKINGREST_KEY_STORE", "none");
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().expect("the makingrest binary runs")
}

struct Seen {
    target: String,
    headers: String,
    body: Value,
}

/// Answers each `(status, body)` in turn, one per connection.
fn serve(responses: Vec<(u16, String)>) -> (String, mpsc::Receiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for (status, body) in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            let header_end = loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    return;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let length = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while buf.len() < header_end + length {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let reason = if status == 200 { "OK" } else { "Error" };
            let reply = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
            let _ = tx.send(Seen {
                target: head.split(' ').nth(1).unwrap_or("").to_string(),
                headers: head.to_ascii_lowercase(),
                body: serde_json::from_slice(&buf[header_end..]).unwrap_or(Value::Null),
            });
        }
    });
    (format!("http://{addr}"), rx)
}

fn chat_reply(content: Option<&str>, calls: Value, extra: Value) -> String {
    let mut message = json!({ "role": "assistant", "content": content, "tool_calls": calls });
    if let (Value::Object(m), Value::Object(e)) = (&mut message, extra) {
        m.extend(e);
    }
    json!({ "choices": [{ "finish_reason": "tool_calls", "message": message }] }).to_string()
}

fn only_run_id(state: &Path) -> String {
    let runs: Vec<_> = fs::read_dir(state.join("runs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(runs.len(), 1, "expected one run, found {runs:?}");
    runs[0].clone()
}

fn text_of(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Exit code of a run the model finished with nothing to prove it: no checks here.
const NEEDS_REVIEW: Option<i32> = Some(8);

#[test]
fn compat_provider_retries_a_429_and_sends_reasoning_back() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let details = json!([{ "type": "reasoning.encrypted", "data": "opaque-blob==", "index": 0 }]);
    let (base, seen) = serve(vec![
        (429, r#"{"error":{"message":"slow down"}}"#.into()),
        (
            200,
            chat_reply(
                Some("Writing the file."),
                json!([{ "id": "c1", "type": "function", "function": { "name": "write_file", "arguments": "{\"path\":\"hello.txt\",\"content\":\"hello\"}" } }]),
                json!({ "reasoning_details": details }),
            ),
        ),
        (
            200,
            chat_reply(
                None,
                json!([{ "id": "c2", "type": "function", "function": { "name": "finish", "arguments": "{\"summary\":\"done\"}" } }]),
                json!({}),
            ),
        ),
    ]);
    let base_url = format!("{base}/v1");
    let out = makingrest(
        &[
            "run",
            "--goal",
            "Create hello.txt",
            "--model",
            "compat:test-model",
            "--base-url",
            &base_url,
            "--api-key-env",
            "MR_TEST_KEY",
            "--workdir",
            work.path().to_str().unwrap(),
        ],
        state.path(),
        &[("MR_TEST_KEY", TEST_KEY)],
    );
    let shown = text_of(&out);
    assert_eq!(out.status.code(), NEEDS_REVIEW, "{shown}");
    assert_eq!(
        fs::read_to_string(work.path().join("hello.txt")).unwrap(),
        "hello"
    );
    assert!(shown.contains("model compat:test-model ("), "{shown}");

    let first = seen.recv().unwrap();
    assert_eq!(first.target, "/v1/chat/completions");
    assert!(
        first
            .headers
            .contains(&format!("authorization: bearer {TEST_KEY}"))
    );
    let _retry = seen.recv().unwrap();
    let third = seen.recv().unwrap();
    let assistant = &third.body["messages"][2];
    assert_eq!(assistant["role"], "assistant");
    assert_eq!(assistant["reasoning_details"], details);

    let run_id = only_run_id(state.path());
    let raw =
        fs::read_to_string(state.path().join("runs").join(&run_id).join("events.jsonl")).unwrap();
    assert!(raw.contains("\"kind\":\"model_error\""), "{raw}");
    assert!(
        raw.contains("opaque-blob=="),
        "reasoning is kept in the log"
    );
    assert!(!raw.contains(TEST_KEY));
    assert!(!shown.contains(TEST_KEY));
    let log = makingrest(&["log", "--run", &run_id], state.path(), &[]);
    let log_text = text_of(&log);
    assert!(log_text.contains("retrying"), "{log_text}");
    assert!(log_text.contains("[with reasoning]"), "{log_text}");
}

#[test]
fn config_defined_provider_with_default_model_and_headers() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (base, seen) = serve(vec![(
        200,
        chat_reply(
            None,
            json!([{ "id": "c1", "type": "function", "function": { "name": "finish", "arguments": "{\"summary\":\"ok\"}" } }]),
            json!({}),
        ),
    )]);
    fs::write(
        state.path().join("config.toml"),
        format!(
            "default_model = \"lab\"\n\n[providers.lab]\nbase_url = \"{base}/v1\"\ndefault_model = \"qwen3-32b\"\nheaders = {{ \"X-Team\" = \"infra\" }}\nextra_body = {{ temperature = 0.2 }}\n{}",
            common::OFFLINE
        ),
    )
    .unwrap();
    let out = makingrest(
        &[
            "run",
            "--goal",
            "g",
            "--workdir",
            work.path().to_str().unwrap(),
        ],
        state.path(),
        &[],
    );
    assert_eq!(out.status.code(), NEEDS_REVIEW, "{}", text_of(&out));
    let req = seen.recv().unwrap();
    assert_eq!(req.body["model"], "qwen3-32b");
    assert_eq!(req.body["temperature"], 0.2);
    assert!(req.headers.contains("x-team: infra"));
    assert!(!req.headers.contains("authorization"));
}

#[test]
fn images_are_refused_for_a_text_only_model_before_any_run() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let png = work.path().join("shot.png");
    fs::write(&png, [137u8, 80, 78, 71]).unwrap();
    let out = makingrest(
        &[
            "run",
            "--goal",
            "g",
            "--model",
            "ollama:llama3.2",
            "--image",
            png.to_str().unwrap(),
            "--workdir",
            work.path().to_str().unwrap(),
        ],
        state.path(),
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(text_of(&out).contains("not marked as accepting images"));
    assert!(!state.path().join("runs").exists());
}

#[test]
fn goal_images_for_an_abliterated_model_depend_on_the_provider() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let png = work.path().join("shot.png");
    fs::write(&png, [137u8, 80, 78, 71]).unwrap();
    // The run id is checked after the images and is not valid, so nothing is ever sent.
    for (model, expected) in [
        (
            "venice:abliteration-abliterated-model-large-v2",
            "bad run id",
        ),
        (
            "uncensuredai:glm-5.3-abliterated",
            "not marked as accepting images",
        ),
    ] {
        let out = makingrest(
            &[
                "run",
                "--goal",
                "g",
                "--model",
                model,
                "--image",
                png.to_str().unwrap(),
                "--run-id",
                "not/valid",
                "--workdir",
                work.path().to_str().unwrap(),
            ],
            state.path(),
            &[
                ("VENICE_API_KEY", TEST_KEY),
                ("UNCENSURED_API_KEY", TEST_KEY),
            ],
        );
        assert_eq!(out.status.code(), Some(1));
        let shown = text_of(&out);
        assert!(shown.contains(expected), "{model}: {shown}");
    }
    assert!(!state.path().join("runs").exists());
}

#[test]
fn missing_keys_and_unknown_providers_fail_clearly() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let wd = work.path().to_str().unwrap();
    let out = makingrest(
        &[
            "run",
            "--goal",
            "g",
            "--model",
            "openrouter:minimax/minimax-m4",
            "--workdir",
            wd,
        ],
        state.path(),
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(text_of(&out).contains("OPENROUTER_API_KEY"));
    let out = makingrest(
        &[
            "run",
            "--goal",
            "g",
            "--model",
            "nowhere:m",
            "--workdir",
            wd,
        ],
        state.path(),
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(text_of(&out).contains("unknown provider `nowhere`"));
    let out = makingrest(&["run", "--goal", "g", "--workdir", wd], state.path(), &[]);
    assert!(text_of(&out).contains("no model given"));
    assert!(!state.path().join("runs").exists());
}

#[test]
fn a_key_written_into_the_config_file_is_refused() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    fs::write(
        state.path().join("config.toml"),
        "[providers.venice]\napi_key = \"sk-should-not-be-here\"\n",
    )
    .unwrap();
    let out = makingrest(
        &[
            "run",
            "--goal",
            "g",
            "--model",
            "venice:qwen-4-max",
            "--workdir",
            work.path().to_str().unwrap(),
        ],
        state.path(),
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    let shown = text_of(&out);
    assert!(shown.contains("api_key_env"), "{shown}");
    assert!(!shown.contains("sk-should-not-be-here"), "{shown}");
}

#[test]
fn providers_lists_presets_and_says_if_keys_are_set() {
    let state = tempfile::tempdir().unwrap();
    let out = makingrest(
        &["providers"],
        state.path(),
        &[("OPENROUTER_API_KEY", TEST_KEY)],
    );
    assert!(out.status.success());
    let shown = text_of(&out);
    let listed: Vec<&str> = shown
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    for name in ["openrouter", "venice", "ollama", "azure", "compat"] {
        assert!(listed.contains(&name), "{name} missing from\n{shown}");
    }
    for removed in ["openai", "anthropic", "gemini"] {
        assert!(
            !listed.contains(&removed),
            "{removed} is still listed in\n{shown}"
        );
    }
    assert!(shown.contains("key OPENROUTER_API_KEY is set"), "{shown}");
    assert!(shown.contains("key VENICE_API_KEY is not set"), "{shown}");
    assert!(!shown.contains(TEST_KEY));
}
