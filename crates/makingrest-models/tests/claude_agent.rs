//! The Claude Code adapter against a stand-in for the `claude` program. No test here signs
//! in, uses a plan, or reaches the network.

use makingrest_models::claude_cli::{self, ClaudeAccount, ClaudeState};
use makingrest_models::{
    AutomaticOutput, ClaudeAgent, Effort, LiveDelta, Message, ModelError, ModelProvider,
    ModelRequest, ProviderKind, ProviderSettings, ToolSpec,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Fake {
    dir: tempfile::TempDir,
    program: PathBuf,
}

impl Fake {
    fn new(turns: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) {
            "claude.exe"
        } else {
            "claude"
        };
        let program = dir.path().join(name);
        std::fs::copy(env!("CARGO_BIN_EXE_makingrest-claude-fixture"), &program).unwrap();
        std::fs::write(dir.path().join("turns.json"), turns.to_string()).unwrap();
        Self { dir, program }
    }

    fn agent(&self, model: &str) -> ClaudeAgent {
        self.agent_with(model, |_| {})
    }

    fn agent_with(&self, model: &str, change: impl FnOnce(&mut ProviderSettings)) -> ClaudeAgent {
        let mut settings = ProviderSettings::new("claude-agent", ProviderKind::ClaudeAgent, "");
        settings.timeout = Duration::from_secs(20);
        change(&mut settings);
        ClaudeAgent::new(model.into(), settings)
            .with_program(&self.program)
            .with_inherited(false, false)
    }

    fn log(&self, key: &str) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("log.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|e| e.get(key).is_some())
            .collect()
    }

    /// The lines of the text of each message sent, over all processes.
    fn sent(&self) -> Vec<Vec<Value>> {
        self.log("sent")
            .iter()
            .map(|e| {
                let text = e["sent"][0]["text"].as_str().unwrap();
                text.lines()
                    .map(|l| serde_json::from_str(l).unwrap_or(json!(l)))
                    .collect()
            })
            .collect()
    }

    fn beats(&self) -> u64 {
        std::fs::metadata(self.dir.path().join("beat")).map_or(0, |m| m.len())
    }

    /// Fails unless the process the fake started is gone too.
    fn assert_all_ended(&self) {
        std::thread::sleep(Duration::from_millis(200));
        let before = self.beats();
        assert!(before > 0, "the process under it never started");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(self.beats(), before, "a process it started still runs");
    }
}

fn reply(text: &str, calls: Value) -> Value {
    json!({"say": json!({"text": text, "tool_calls": calls}).to_string()})
}

fn request(messages: Vec<Message>) -> ModelRequest {
    ModelRequest {
        messages,
        tools: vec![ToolSpec {
            name: "read_file".into(),
            description: "Reads a file".into(),
            parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }],
    }
}

fn start() -> Vec<Message> {
    vec![
        Message::system("You are careful."),
        Message::user("Read a.txt"),
    ]
}

fn read_call() -> Value {
    json!([{"name": "read_file", "arguments": {"path": "a.txt"}}])
}

#[test]
fn a_tool_call_comes_back_and_the_next_turn_sends_only_what_is_new() {
    let fake = Fake::new(json!([
        reply("Reading.", read_call()),
        reply("It says hello.", json!([])),
    ]));
    let mut agent = fake.agent("sonnet");
    let mut messages = start();
    let first = agent.complete(&request(messages.clone())).unwrap();
    let call = first.message.tool_calls[0].clone();
    assert_eq!(first.message.text(), "Reading.");
    assert_eq!(
        (call.name.as_str(), call.arguments.as_str()),
        ("read_file", r#"{"path":"a.txt"}"#)
    );
    let usage = first.usage.unwrap();
    assert_eq!((usage.prompt_tokens, usage.cached_tokens), (100, 70));
    assert_eq!(
        (usage.completion_tokens, usage.cost_micros),
        (5, Some(10_000))
    );

    messages.push(first.message);
    messages.push(Message::tool_result(&call.id, "hello"));
    let second = agent.complete(&request(messages)).unwrap();
    assert_eq!(second.message.text(), "It says hello.");
    assert!(second.message.tool_calls.is_empty());
    // The program reports the total so far; each reply is given its own part.
    assert_eq!(second.usage.unwrap().cost_micros, Some(10_000));

    let started = fake.log("started");
    assert_eq!(started.len(), 1, "one process for the conversation");
    let sent = fake.sent();
    assert_eq!(sent[0], [json!({"role": "user", "content": "Read a.txt"})]);
    assert_eq!(
        sent[1],
        [json!({"role": "tool", "name": "read_file", "content": "hello"})]
    );
}

#[test]
fn it_starts_with_nothing_of_its_own_to_run_and_cleans_up() {
    let fake = Fake::new(json!([reply("ok", json!([]))]));
    let mut agent = fake.agent("opus");
    agent.complete(&request(start())).unwrap();
    let started = fake.log("started").remove(0);
    let args: Vec<&str> = started["started"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let value = |flag: &str| args[args.iter().position(|a| *a == flag).unwrap() + 1];
    assert_eq!(value("--model"), "opus");
    assert_eq!(value("--tools"), "");
    assert_eq!(value("--permission-mode"), "dontAsk");
    for flag in [
        "--safe-mode",
        "--strict-mcp-config",
        "--no-session-persistence",
    ] {
        assert!(args.contains(&flag), "{flag}");
    }
    // Bare mode would leave out some ways to sign in.
    assert!(!args.contains(&"--bare"));
    assert!(!args.iter().any(|a| a.contains("dangerously")));
    let system = started["system"].as_str().unwrap();
    assert!(system.starts_with("You are careful."), "{system}");
    assert!(system.contains("\"name\":\"read_file\""), "{system}");
    // The prompt can hold private things, so it goes in a file and not on the command line.
    assert!(!args.iter().any(|a| a.contains("careful")));

    let folder = PathBuf::from(started["cwd"].as_str().unwrap());
    assert!(folder.exists());
    drop(agent);
    assert!(!folder.exists());
}

#[test]
fn each_alias_and_full_ids_reach_the_program() {
    for model in [
        "opus",
        "sonnet",
        "haiku",
        "fable",
        "claude-opus-5-6",
        "sonnet[1m]",
    ] {
        let fake = Fake::new(json!([reply("ok", json!([]))]));
        fake.agent(model).complete(&request(start())).unwrap();
        let started = fake.log("started").remove(0);
        let args = started["started"].as_array().unwrap();
        let at = args.iter().position(|a| a == "--model").unwrap();
        assert_eq!(args[at + 1], model);
    }
    let fake = Fake::new(json!([]));
    let error = fake.agent("gpt-5").complete(&request(start())).unwrap_err();
    assert!(error.to_string().contains("opus, sonnet"), "{error}");
    assert!(fake.log("started").is_empty());
}

#[test]
fn a_changed_history_or_a_dead_process_starts_over_with_everything() {
    let mut dies = reply("Reading.", read_call());
    dies["then_exit"] = json!(true);
    let fake = Fake::new(json!([
        dies,
        reply("Still here.", json!([])),
        reply("Compacted.", json!([])),
    ]));
    let mut agent = fake.agent("sonnet");
    let mut messages = start();
    let first = agent.complete(&request(messages.clone())).unwrap();
    let id = first.message.tool_calls[0].id.clone();
    messages.push(first.message);
    messages.push(Message::tool_result(id, "hello"));
    std::thread::sleep(Duration::from_millis(300));
    let second = agent.complete(&request(messages)).unwrap();
    assert_eq!(second.message.text(), "Still here.");

    let shorter = vec![
        Message::system("You are careful."),
        Message::user("Summary: a.txt was read."),
    ];
    let third = agent.complete(&request(shorter)).unwrap();
    assert_eq!(third.message.text(), "Compacted.");

    assert_eq!(fake.log("started").len(), 3);
    let sent = fake.sent();
    let roles: Vec<&str> = sent[1]
        .iter()
        .map(|l| l["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool"]);
    assert_eq!(sent[1][1]["tool_calls"], read_call());
    assert_eq!(sent[2].len(), 1);
}

#[test]
fn a_question_on_the_side_leaves_the_run_s_process_alone() {
    let fake = Fake::new(json!([
        reply("One.", json!([])),
        {"say": "A summary."},
        reply("Two.", json!([])),
    ]));
    let mut agent = fake.agent("sonnet");
    let mut messages = start();
    let first = agent.complete(&request(messages.clone())).unwrap();
    let aside = ModelRequest {
        messages: vec![Message::user("Summarize this.")],
        tools: vec![],
    };
    assert_eq!(agent.complete(&aside).unwrap().message.text(), "A summary.");
    messages.push(first.message);
    messages.push(Message::user("Go on."));
    assert_eq!(
        agent.complete(&request(messages)).unwrap().message.text(),
        "Two."
    );
    assert_eq!(fake.log("started").len(), 2);
    assert_eq!(fake.sent()[1], [json!("Summarize this.")]);
    assert_eq!(fake.sent()[2].len(), 1);
}

#[test]
fn text_thinking_and_calls_are_shown_as_they_come() {
    let mut turn = reply("Reading it now.", read_call());
    turn["thinking"] = json!("Which file?");
    let fake = Fake::new(json!([turn]));
    let (mut text, mut pieces) = (String::new(), 0);
    let (mut thinking, mut names, mut input) = (String::new(), vec![], String::new());
    fake.agent("sonnet")
        .complete_live(&request(start()), &mut |delta| match delta {
            LiveDelta::Text(t) => {
                text.push_str(&t);
                pieces += 1;
            }
            LiveDelta::Thinking(t) => thinking.push_str(&t),
            LiveDelta::ToolStart(n) => names.push(n),
            LiveDelta::ToolInput(i) => input.push_str(&i),
        })
        .unwrap();
    assert_eq!(text, "Reading it now.");
    assert!(pieces > 1, "it came in one piece");
    assert_eq!(thinking, "Which file?");
    assert_eq!(names, ["read_file"]);
    assert_eq!(input, r#"{"path":"a.txt"}"#);
}

#[test]
fn a_malformed_reply_is_asked_for_once_more_and_then_given_up() {
    let broken =
        json!({"say": "{\"text\": \"\", \"tool_calls\": [{\"name\": \"read_file\", \"argu"});
    let fake = Fake::new(json!([broken, reply("", read_call())]));
    let response = fake.agent("sonnet").complete(&request(start())).unwrap();
    assert_eq!(response.message.tool_calls.len(), 1);
    // Both replies count.
    let usage = response.usage.unwrap();
    assert_eq!(
        (usage.completion_tokens, usage.cost_micros),
        (10, Some(20_000))
    );
    let sent = fake.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1][0]["role"], "runtime");
    assert_eq!(fake.log("started").len(), 1);

    let fake = Fake::new(json!([broken, broken]));
    let error = fake
        .agent("sonnet")
        .complete(&request(start()))
        .unwrap_err();
    assert!(matches!(error, ModelError::BadResponse(_)), "{error}");
}

#[test]
fn lines_that_are_not_the_protocol_are_passed_over() {
    let mut turn = reply("Fine.", json!([]));
    turn["raw"] = json!([
        "A new version is out!",
        "",
        "{\"type\": \"unheard_of\"}",
        "{broken"
    ]);
    let fake = Fake::new(json!([turn]));
    let response = fake.agent("sonnet").complete(&request(start())).unwrap();
    assert_eq!(response.message.text(), "Fine.");
}

#[test]
fn a_reply_cut_off_at_the_limit_runs_nothing() {
    let fake = Fake::new(json!([{
        "say": "{\"text\": \"Half\", \"tool_calls\": [{\"name\": \"read_file\", \"arguments\": {\"pa",
        "stop_reason": "max_tokens",
    }]));
    let response = fake.agent("sonnet").complete(&request(start())).unwrap();
    assert!(response.truncated());
    assert_eq!(response.message.text(), "Half");
    assert!(response.message.tool_calls.is_empty());
}

#[test]
fn a_stop_ends_the_program_and_all_it_started() {
    let fake = Fake::new(json!([{"hang": true}, reply("Back.", json!([]))]));
    let mut agent = fake.agent("sonnet");
    let began = Instant::now();
    let error = agent
        .complete_until(&request(start()), None, &|| fake.beats() > 3)
        .unwrap_err();
    assert!(matches!(error, ModelError::Stopped), "{error}");
    assert!(began.elapsed() < Duration::from_secs(15));
    fake.assert_all_ended();
    // The next request works again, from the whole history.
    let response = agent.complete(&request(start())).unwrap();
    assert_eq!(response.message.text(), "Back.");
}

#[test]
fn silence_past_the_timeout_ends_the_program_and_can_be_retried() {
    let fake = Fake::new(json!([{"hang": true}]));
    let mut agent = fake.agent_with("sonnet", |s| s.timeout = Duration::from_secs(2));
    let error = agent.complete(&request(start())).unwrap_err();
    assert!(error.is_retryable(), "{error}");
    fake.assert_all_ended();
}

#[test]
fn dropping_the_provider_ends_an_idle_program() {
    let fake = Fake::new(json!([reply("ok", json!([]))]));
    let mut agent = fake.agent("sonnet");
    agent.complete(&request(start())).unwrap();
    drop(agent);
    // A running program cannot be deleted on Windows.
    std::fs::remove_file(&fake.program).unwrap();
}

#[test]
fn a_missing_program_says_how_to_get_it() {
    let settings = ProviderSettings::new("claude-agent", ProviderKind::ClaudeAgent, "");
    let error = ClaudeAgent::new("opus".into(), settings)
        .with_program(Path::new("no-such-folder").join("claude"))
        .complete(&request(start()))
        .unwrap_err();
    assert!(!error.is_retryable());
    assert!(error.to_string().contains("not installed"), "{error}");
}

#[test]
fn a_missing_sign_in_is_said_plainly_and_leaks_nothing() {
    for turn in [
        json!({"fail": {"result": "Not logged in · Please run /login"}}),
        json!({"fail": {"result": "Failed to authenticate", "api_error_status": 401}}),
        json!({"exit": 1, "stderr": "OAuth token has expired sk-ant-oat01-secret for me@example.com"}),
    ] {
        let fake = Fake::new(json!([turn]));
        let error = fake.agent("opus").complete(&request(start())).unwrap_err();
        assert!(!error.is_retryable(), "{error}");
        let text = error.to_string();
        assert!(text.contains("claude auth login"), "{text}");
        assert!(!text.contains("sk-ant") && !text.contains("me@"), "{text}");
    }
    let fake = Fake::new(json!([
        {"exit": 1, "stderr": "crashed with sk-ant-oat01-secret for me@example.com"},
    ]));
    let text = fake
        .agent("opus")
        .complete(&request(start()))
        .unwrap_err()
        .to_string();
    assert!(text.contains("crashed"), "{text}");
    assert!(!text.contains("sk-ant") && !text.contains("me@"), "{text}");
}

#[test]
fn tools_of_its_own_are_refused() {
    for (init, words) in [
        (json!({"tools": ["Bash"]}), "tools of its own"),
        (json!({"mcp_servers": [{"name": "x"}]}), "tools of its own"),
    ] {
        let fake = Fake::new(json!([{"init": init, "say": "x"}]));
        let error = fake.agent("opus").complete(&request(start())).unwrap_err();
        assert!(error.to_string().contains(words), "{error}");
        assert!(!error.is_retryable());
    }
}

#[test]
fn every_kind_of_account_gets_an_answer() {
    // What `apiKeySource` is for a plan or a cloud provider, and for the kinds of API key.
    for source in [
        json!("none"),
        json!(null),
        json!("ANTHROPIC_API_KEY"),
        json!("apiKeyHelper"),
        json!("/login managed key"),
    ] {
        let mut turn = reply("Reading.", read_call());
        turn["init"] = json!({"apiKeySource": source});
        let fake = Fake::new(json!([turn]));
        let answer = fake.agent("opus").complete(&request(start())).unwrap();
        assert_eq!(answer.message.text(), "Reading.", "{source}");
        assert_eq!(answer.message.tool_calls.len(), 1, "{source}");
    }
}

/// Runs itself again with an account set in the environment, because changing the
/// environment of a running test would reach the others.
#[test]
fn an_account_in_the_environment_reaches_the_program() {
    const AGAIN: &str = "MAKINGREST_TEST_ACCOUNT_ENV";
    if let Ok(names) = std::env::var(AGAIN) {
        let fake = Fake::new(json!([reply("ok", json!([]))]));
        let answer = fake.agent("opus").complete(&request(start())).unwrap();
        assert_eq!(answer.message.text(), "ok");
        let started = fake.log("started").remove(0);
        let expected: Vec<&str> = names.split_terminator(',').collect();
        assert_eq!(started["account_env"], json!(expected));
        return;
    }
    const ALL: [&str; 6] = [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ];
    for set in [
        // Nothing set: Claude Code is left with its own sign in, such as a plan.
        &[][..],
        &["ANTHROPIC_API_KEY"],
        &["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL"],
        &["CLAUDE_CODE_USE_BEDROCK"],
        &["CLAUDE_CODE_USE_VERTEX"],
        &["CLAUDE_CODE_USE_FOUNDRY"],
    ] {
        let mut again = std::process::Command::new(std::env::current_exe().unwrap());
        again.args([
            "an_account_in_the_environment_reaches_the_program",
            "--exact",
        ]);
        for name in ALL {
            again.env_remove(name);
        }
        for name in set {
            again.env(name, "1");
        }
        let done = again.env(AGAIN, set.join(",")).output().unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        assert!(
            done.status.success() && said.contains("1 passed"),
            "{set:?}: {said}"
        );
    }
}

#[test]
fn failures_are_told_apart() {
    let fail = |turn: Value| {
        let fake = Fake::new(json!([turn]));
        fake.agent("opus").complete(&request(start())).unwrap_err()
    };
    let limit = fail(json!({
        "limit": {"status": "rejected", "rateLimitType": "five_hour"},
        "fail": {"result": "You've hit your limit", "api_error_status": 429},
    }));
    assert!(
        limit.to_string().contains("five hour usage limit"),
        "{limit}"
    );
    assert!(!limit.is_retryable(), "waiting a minute does not help");
    let busy = fail(json!({"fail": {"result": "Overloaded", "api_error_status": 529}}));
    assert!(busy.is_retryable(), "{busy}");
    let unknown = fail(json!({
        "fail": {"result": "There's an issue with the selected model", "api_error_status": 404},
    }));
    assert!(!unknown.is_retryable());
    assert!(unknown.to_string().contains("selected model"), "{unknown}");
}

#[test]
fn the_status_says_what_is_missing() {
    let fake = Fake::new(json!([]));
    let status = claude_cli::status_of(&fake.program);
    assert_eq!(status.state, ClaudeState::Unknown);
    assert_eq!(status.version.as_deref(), Some("2.1.358"));
    for (auth, state, account) in [
        (
            json!({"loggedIn": false, "authMethod": "none"}),
            ClaudeState::NotSignedIn,
            None,
        ),
        (
            json!({"loggedIn": true, "authMethod": "api_key", "apiKeySource": "ANTHROPIC_API_KEY"}),
            ClaudeState::Ready,
            Some(ClaudeAccount::ApiKey),
        ),
        (
            json!({"loggedIn": true, "authMethod": "third_party", "apiProvider": "bedrock"}),
            ClaudeState::Ready,
            Some(ClaudeAccount::Bedrock),
        ),
        (
            json!({"loggedIn": true, "authMethod": "claude.ai", "subscriptionType": "pro", "email": "me@example.com"}),
            ClaudeState::Ready,
            Some(ClaudeAccount::Plan),
        ),
    ] {
        std::fs::write(fake.dir.path().join("auth.json"), auth.to_string()).unwrap();
        let status = claude_cli::status_of(&fake.program);
        assert_eq!((status.state, status.account), (state, account));
        assert!(!format!("{status:?}").contains("me@"));
    }
}

const AUTOMATIC: AutomaticOutput = AutomaticOutput {
    max_output_tokens: Some(16_000),
    low_reasoning: true,
};

/// The reply limit and the effort each process was started with.
fn limits(fake: &Fake) -> Vec<(Option<String>, Option<String>)> {
    fake.log("started")
        .iter()
        .map(|entry| {
            let args = entry["started"].as_array().unwrap();
            let effort = args
                .iter()
                .position(|a| a == "--effort")
                .map(|at| args[at + 1].as_str().unwrap().to_string());
            (entry["output_limit"].as_str().map(str::to_string), effort)
        })
        .collect()
}

fn pair(limit: &str, effort: &str) -> (Option<String>, Option<String>) {
    let given = |s: &str| (!s.is_empty()).then(|| s.to_string());
    (given(limit), given(effort))
}

#[test]
fn automatic_limits_start_a_process_of_their_own_which_is_then_reused() {
    let fake = Fake::new(json!([
        reply("One.", json!([])),
        reply("Two.", json!([])),
        reply("Three.", json!([])),
    ]));
    let mut agent = fake.agent_with("sonnet", |s| s.capabilities.reasoning = true);
    let mut messages = start();
    for (controls, text) in [
        (AUTOMATIC, "One."),
        (AUTOMATIC, "Two."),
        (AutomaticOutput::default(), "Three."),
    ] {
        assert_eq!(agent.automatic_output(controls), controls);
        let response = agent.complete(&request(messages.clone())).unwrap();
        agent.automatic_output(AutomaticOutput::default());
        assert_eq!(response.message.text(), text);
        messages.push(response.message);
        messages.push(Message::user("go on"));
    }
    assert_eq!(limits(&fake), [pair("16000", "low"), pair("", "")]);
    assert_eq!(fake.log("started")[0]["thinking_limit"], "1024");
    let sent = fake.sent();
    assert_eq!(sent[1].len(), 1, "the same process gets only what is new");
    assert!(sent[2].len() > 1, "a new one gets the whole history");
}

#[test]
fn configured_and_inherited_settings_win_over_automatic_ones_field_by_field() {
    type Configure = fn(&mut ProviderSettings);
    let cases: [(Configure, (bool, bool), _); 5] = [
        (
            |s| s.max_output_tokens = Some(50_000),
            (false, false),
            pair("50000", "low"),
        ),
        (
            |s| s.effort = Some(Effort::High),
            (false, false),
            pair("16000", "high"),
        ),
        (
            |s| s.capabilities.reasoning = false,
            (false, false),
            pair("16000", ""),
        ),
        (|_| {}, (true, false), pair("", "low")),
        (|_| {}, (false, true), pair("16000", "")),
    ];
    for (configure, (limit, effort), expected) in cases {
        let fake = Fake::new(json!([reply("ok", json!([]))]));
        let mut agent = fake
            .agent_with("sonnet", |s| {
                s.capabilities.reasoning = true;
                configure(s);
            })
            .with_inherited(limit, effort);
        let applied = agent.automatic_output(AUTOMATIC);
        agent.complete(&request(start())).unwrap();
        assert_eq!(limits(&fake), std::slice::from_ref(&expected));
        assert_eq!(
            applied.max_output_tokens.is_some(),
            expected.0.as_deref() == Some("16000")
        );
        assert_eq!(applied.low_reasoning, expected.1.as_deref() == Some("low"));
    }
}

#[test]
fn a_reply_cut_off_at_an_automatic_limit_is_not_continued_unseen() {
    let turn = json!({
        "say": "{\"text\": \"Half\", \"tool_calls\": [{\"name\": \"read_file\", \"arguments\": {\"pa",
        "stop_reason": "max_tokens",
        "goes_on": "th\": \"a.txt\"}}]}",
    });
    let fake = Fake::new(json!([turn, reply("Shorter.", json!([]))]));
    let mut agent = fake.agent("sonnet");
    let applied = agent.automatic_output(AUTOMATIC);
    assert_eq!(applied.max_output_tokens, Some(16_000));
    let response = agent.complete(&request(start())).unwrap();
    assert!(response.truncated());
    assert_eq!(response.message.text(), "Half");
    // The call it had begun shows what to ask for again. Its arguments do not parse.
    let call = &response.message.tool_calls[0];
    assert_eq!(call.name, "read_file");
    assert!(serde_json::from_str::<Value>(&call.arguments).is_err());
    let usage = response.usage.unwrap();
    assert_eq!((usage.prompt_tokens, usage.completion_tokens), (10, 5));
    // The bound still holds, so the caller recovers inside it, in a new process.
    assert_eq!(agent.automatic_output(AUTOMATIC), applied);
    let next = agent.complete(&request(start())).unwrap();
    assert_eq!(next.message.text(), "Shorter.");
    assert_eq!(limits(&fake), [pair("16000", ""), pair("16000", "")]);

    // Without an automatic limit Claude Code goes on as it always did.
    let fake = Fake::new(json!([turn]));
    let response = fake.agent("sonnet").complete(&request(start())).unwrap();
    assert!(!response.truncated());
    assert_eq!(
        response.message.tool_calls[0].arguments,
        r#"{"path":"a.txt"}"#
    );
}

#[test]
fn refused_automatic_limits_are_dropped_and_the_request_goes_again() {
    let fake = Fake::new(json!([
        {"fail": {
            "result": "API Error: 400 max_tokens: 16000 > 8192, which is the maximum allowed",
            "api_error_status": 400,
        }},
        reply("ok", json!([])),
    ]));
    std::fs::write(fake.dir.path().join("no_effort"), "").unwrap();
    let mut agent = fake.agent_with("sonnet", |s| s.capabilities.reasoning = true);
    agent.automatic_output(AUTOMATIC);
    let response = agent.complete(&request(start())).unwrap();
    assert_eq!(response.message.text(), "ok");
    assert_eq!(
        limits(&fake),
        [pair("16000", "low"), pair("16000", ""), pair("", "")]
    );
    assert_eq!(
        agent.automatic_output(AUTOMATIC),
        AutomaticOutput::default()
    );
}
