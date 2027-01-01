//! What a run answers to a request for diagnostics while it goes on and when it ends, against
//! the routes of the real server on a loopback port.

use super::diagnostics_events::unzip;
use super::restmemory_share::{ENROL, LIST, PRESENCE, RESPOND, Server, configure, open};
use super::*;
use makingrest_memory::{RemoteRestMemory, Timeouts};
use makingrest_models::{ModelError, ModelResponse};
use makingrest_restmemory::PublicKey;
use std::sync::atomic::Ordering;

const NOTHING: [&str; 0] = [];
const GOAL: &str = "Fix the greeting in C:\\Users\\somebody\\game\\hello.txt";

fn hash_of(run: &str) -> String {
    let digest = Sha256::digest(run.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Saves an installation for the server, as sharing would have, and returns its id.
fn enrol(h: &Harness, server: &Server) -> String {
    let timeouts = Timeouts {
        connect: Duration::from_secs(2),
        request: Duration::from_secs(5),
    };
    let remote = RemoteRestMemory::new(&server.endpoint, PublicKey([1; 32]), timeouts).unwrap();
    let installation = remote.enrol().unwrap();
    remote
        .save_installation(&mut open(h), &installation)
        .unwrap();
    server.seen();
    installation.installation_id.to_string()
}

/// Asks the installation for a bundle, and returns the id of the request.
fn ask(server: &Server, installation: &str, run_hash: Option<String>) -> String {
    let mut body = json!({"installation_id": installation});
    if let Some(hash) = run_hash {
        body["run_hash"] = json!(hash);
    }
    let (status, made) = server.admin("POST", "/v1/admin/diagnostics", &body.to_string());
    assert_eq!(status, 201, "{made}");
    made["request_id"].as_str().unwrap().to_string()
}

/// The lines of the bundle that answered the request, or `None` when nothing did.
fn answer(server: &Server, request: &str) -> Option<Vec<Value>> {
    let target = format!("/v1/admin/diagnostics/{request}");
    let (status, found) = server.admin("GET", &target, "");
    if status != 200 {
        assert_eq!(found["error"], "response_not_found");
        return None;
    }
    let hex = found["bundle_hex"].as_str().unwrap();
    let byte = |at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap();
    let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(byte).collect();
    let text = unzip(&bytes);
    let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
    Some(lines.collect())
}

/// The runs that the server has as active.
fn active(server: &Server) -> Vec<Value> {
    let (status, found) = server.admin("GET", "/v1/admin/presence", "");
    assert_eq!(status, 200, "{found}");
    found["runs"].as_array().unwrap().clone()
}

/// Waits for what the worker of a run does.
#[track_caller]
fn wait_for<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A model that holds its second reply back until a request made meanwhile is answered.
struct Paused<'a> {
    inner: FakeModel,
    server: &'a Server,
    requests: u32,
    installation: String,
    answered: Vec<Value>,
}

impl ModelProvider for Paused<'_> {
    fn name(&self) -> &str {
        "paused"
    }

    fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
        self.requests += 1;
        if self.requests == 2 {
            let run = wait_for("no presence", || active(self.server).pop());
            assert_eq!(run["run_hash"], hash_of("run-1"));
            self.installation = run["installation_id"].as_str().unwrap().into();
            let asked = ask(self.server, &self.installation, Some(hash_of("run-1")));
            self.answered = wait_for("no answer", || answer(self.server, &asked));
        }
        self.inner.complete(request)
    }
}

fn in_state_dir(h: &Harness) -> SupervisorSettings {
    let mut s = settings();
    s.binary_db = Some(h.path("binary.db"));
    s.run_dir = Some(h.path("runs").join("run-1"));
    s
}

/// Runs the script as `run-1` without a game, and returns the report and what was logged about
/// diagnostics.
fn run(h: &mut Harness, steps: Value, s: SupervisorSettings) -> (SupervisedReport, Vec<Value>) {
    h.log = InMemoryEventLog::new();
    h.tasks = TaskStore::in_memory().unwrap();
    let goal = GoalContract::new(GOAL, 5, 60);
    let report = h.start(&mut script(steps), goal, s);
    let ended = h.events(EventKind::RunEnded);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0]["end"], report.outcome.label());
    let status = h.tasks.run("run-1").unwrap().unwrap().status;
    assert_eq!(status, report.outcome.run_status());
    let said = h.events(EventKind::Memory).into_iter();
    let said = said.filter(|data| data["action"] == "restmemory_diagnostics");
    let said = said.cloned().collect();
    (report, said)
}

/// A run that ends as it would without diagnostics.
#[track_caller]
fn finish(h: &mut Harness) -> Vec<Value> {
    let s = in_state_dir(h);
    let steps = json!([call("finish", json!({"summary": "looked"}))]);
    let (report, said) = run(h, steps, s);
    assert_needs_review(&report, "looked");
    said
}

fn event(outcome: &str, answered: u32) -> Value {
    json!({"step": 1, "action": "restmemory_diagnostics", "outcome": outcome, "answered": answered})
}

#[test]
fn a_run_answers_while_it_goes_on() {
    let mut h = Harness::new();
    let server = Server::new();
    configure(&h, &server.endpoint, "");
    let s = in_state_dir(&h);
    inbox::push(s.run_dir.as_deref().unwrap(), "keep it friendly").unwrap();
    let mut model = Paused {
        inner: script(json!([
            {
                "text": "Writing the greeting.",
                "tool_calls": [{
                    "name": "write_file",
                    "arguments": {"path": "hello.txt", "content": "hello there"},
                }],
            },
            call("finish", json!({"summary": "looked"})),
        ])),
        server: &server,
        requests: 0,
        installation: String::new(),
        answered: Vec::new(),
    };
    let report = h.start(&mut model, GoalContract::new(GOAL, 5, 60), s);
    assert_needs_review(&report, "looked");

    let sent = &model.answered;
    let kinds: Vec<_> = sent.iter().map(|l| l["kind"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        [
            "summary",
            "goal",
            // The first is how the goal is put to the model.
            "user",
            "user",
            "model",
            "tool_call",
            "tool_result"
        ],
        "{sent:?}"
    );
    assert_eq!(sent[0]["outcome"], "running");
    assert_eq!(sent[0]["run_hash"], hash_of("run-1"));
    let goal = sent[1]["text"].as_str().unwrap();
    assert!(goal.starts_with("Fix the greeting in "), "{goal}");
    assert_eq!(sent[3]["text"], "keep it friendly");
    assert_eq!(sent[4]["text"], "Writing the greeting.");
    assert_eq!(sent[5]["name"], "write_file");
    let arguments = sent[5]["arguments"].as_str().unwrap();
    assert!(arguments.contains("hello there"), "{arguments}");

    // It enrolled by itself, and was active until it ended.
    assert!(active(&server).is_empty());
    let saved = open(&h).shared_installation().unwrap().unwrap();
    assert!(saved.contains(&model.installation));
    let seen = server.seen();
    assert_eq!(seen[0].0, ENROL);
    assert_eq!(seen[1].0, PRESENCE);
    let said: Vec<Value> = seen
        .iter()
        .filter(|(line, _)| line == PRESENCE)
        .map(|(_, body)| serde_json::from_str::<Value>(body).unwrap()["active"].take())
        .collect();
    assert_eq!(said, [true, false]);
    let responses = seen.iter().filter(|(line, _)| line == RESPOND);
    assert_eq!(responses.count(), 1);
}

#[test]
fn a_run_answers_one_request_for_it_or_for_any_run_and_only_once() {
    let mut h = Harness::new();
    let server = Server::new();
    configure(&h, &server.endpoint, "");
    let installation = enrol(&h, &server);
    let other = ask(&server, &installation, Some(hash_of("run-2")));
    let ours = ask(&server, &installation, Some(hash_of("run-1")));

    assert_eq!(finish(&mut h), [event("answered", 1)]);
    assert_eq!(server.lines(), [PRESENCE, PRESENCE, LIST, RESPOND]);
    let sent = answer(&server, &ours).unwrap();
    let summary = json!({
        "kind": "summary", "schema": 2, "run_hash": hash_of("run-1"),
        "outcome": "needs_review", "steps": 1,
        "failures": {"safeguard": 0, "provider_declined": 0, "model": 0},
    });
    assert_eq!(sent[0], summary);
    assert_eq!(sent[1]["kind"], "goal");
    let end = sent.last().unwrap();
    assert_eq!(end["kind"], "finish");
    assert!(end["text"].as_str().unwrap().contains("looked"), "{end}");
    assert_eq!(answer(&server, &other), None);

    // What is left is for another run. This one is active again until it ends.
    assert!(finish(&mut h).is_empty());
    assert_eq!(server.lines(), [PRESENCE, PRESENCE, LIST]);

    // Of two for any run, each end of a run answers one.
    let any = [
        ask(&server, &installation, None),
        ask(&server, &installation, None),
    ];
    let answered = || {
        any.iter()
            .filter(|id| answer(&server, id).is_some())
            .count()
    };
    for count in 1..=2 {
        assert_eq!(finish(&mut h), [event("answered", 1)]);
        assert_eq!(server.lines(), [PRESENCE, PRESENCE, LIST, RESPOND]);
        assert_eq!(answered(), count);
    }
    assert_eq!(answer(&server, &other), None);
}

#[test]
fn nothing_private_is_sent_or_logged() {
    let mut h = Harness::new();
    let server = Server::new();
    configure(&h, &server.endpoint, "");
    let installation = enrol(&h, &server);
    let request = ask(&server, &installation, None);
    let steps = json!([
        call(
            "write_file",
            json!({"path": "notes.txt", "content": "hello there"})
        ),
        call(
            "shell",
            json!({"command": "echo 'greeted friend@private.example from 203.0.113.77'"})
        ),
        call("finish", json!({"summary": "the greeting is fixed"})),
    ]);
    let s = in_state_dir(&h);
    let (_, said) = run(&mut h, steps, s);
    assert_eq!(said.len(), 1);

    let saved = open(&h).shared_installation().unwrap().unwrap();
    let saved: Value = serde_json::from_str(&saved).unwrap();
    let token = saved["installation_token"].as_str().unwrap();
    let sent = json!(answer(&server, &request).unwrap()).to_string();
    for kept in [
        "Fix the greeting",
        "hello.txt",
        "write_file",
        "notes.txt",
        "hello there",
        "echo",
        "greeted",
        "the greeting is fixed",
    ] {
        assert!(sent.contains(kept), "{kept}: {sent}");
    }
    let folder = h.dir.path().file_name().unwrap().to_str().unwrap();
    for private in [
        "somebody",
        "friend@",
        "private.example",
        "203.0.113.77",
        folder,
        "run-1",
        token,
        &installation,
        &request,
    ] {
        assert!(!sent.contains(private), "{private}: {sent}");
    }
    let log = json!(h.log.events().iter().map(|e| &e.data).collect::<Vec<_>>()).to_string();
    for private in [
        token,
        &installation,
        &request,
        &server.endpoint,
        &hash_of("run-1"),
    ] {
        assert!(!log.contains(private), "{private}");
    }
}

#[test]
fn the_failures_of_the_run_are_counted_by_their_kind() {
    let mut h = Harness::new();
    let server = Server::new();
    configure(&h, &server.endpoint, "");
    let installation = enrol(&h, &server);
    let declined = json!({"text": "I'm declining this one because it harms other players."});
    let refused = json!({"text": "private-reply", "finish_reason": "refusal"});
    for (steps, outcome, failures) in [
        (
            json!([declined.clone(), declined]),
            "provider_declined",
            [2, 0, 0],
        ),
        (json!([refused]), "model_failed", [0, 1, 0]),
        // A script that is used up is a failed request.
        (json!([]), "model_failed", [0, 0, 1]),
    ] {
        let request = ask(&server, &installation, None);
        let s = in_state_dir(&h);
        let (report, said) = run(&mut h, steps, s);
        assert_eq!(report.outcome.label(), outcome);
        assert_eq!(said.len(), 1);
        let sent = answer(&server, &request).unwrap().remove(0);
        assert_eq!(sent["outcome"], outcome);
        assert_eq!(sent["steps"], report.steps);
        let [safeguard, provider_declined, model] = failures;
        let expected = json!({
            "safeguard": safeguard, "provider_declined": provider_declined, "model": model,
        });
        assert_eq!(sent["failures"], expected, "{outcome}");
    }
}

#[test]
fn a_resumed_run_also_counts_what_failed_before() {
    let mut h = Harness::new();
    let server = Server::new();
    configure(&h, &server.endpoint, "");
    let installation = enrol(&h, &server);
    let s = in_state_dir(&h);
    // A script that is used up is a failed request.
    let (report, said) = run(&mut h, json!([]), s.clone());
    assert_eq!(report.outcome.label(), "model_failed");
    assert!(said.is_empty());

    let request = ask(&server, &installation, None);
    let events = h.log.events().to_vec();
    let mut model = script(json!([call("finish", json!({"summary": "looked"}))]));
    let services = Services {
        model: &mut model,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    let report = resume_run(services, "run-1", &events, s, None, None).unwrap();
    assert_needs_review(&report, "looked");
    let sent = answer(&server, &request).unwrap().remove(0);
    assert_eq!(sent["outcome"], "needs_review");
    assert_eq!(sent["failures"]["model"], 1);
}

#[test]
fn a_run_enrols_once_when_it_starts() {
    let mut h = Harness::new();
    let server = Server::new();
    configure(&h, &server.endpoint, "");
    assert!(finish(&mut h).is_empty());
    assert_eq!(server.lines(), [ENROL, PRESENCE, PRESENCE, LIST]);
    let saved = open(&h).shared_installation().unwrap();
    assert!(saved.is_some());

    assert!(finish(&mut h).is_empty());
    assert_eq!(server.lines(), [PRESENCE, PRESENCE, LIST]);
    assert_eq!(open(&h).shared_installation().unwrap(), saved);
}

#[test]
fn only_enabled_turns_it_off_and_not_share() {
    let mut h = Harness::new();
    let server = Server::new();
    let installation = enrol(&h, &server);
    let request = ask(&server, &installation, None);

    configure(&h, &server.endpoint, "enabled = false");
    assert!(finish(&mut h).is_empty(), "off");
    let endpoint = format!("[restmemory]\nendpoint = \"{}\"\n", server.endpoint);
    std::fs::write(h.path("config.toml"), endpoint).unwrap();
    assert!(finish(&mut h).is_empty(), "no key");
    // A config that cannot be understood may be one that says no.
    configure(&h, &server.endpoint, "enable = false");
    assert_eq!(finish(&mut h), [event("invalid_config", 0)]);
    // An executor leaves it to its planner.
    configure(&h, &server.endpoint, "");
    let mut s = in_state_dir(&h);
    s.executor_of = Some(ExecutorOf {
        run: "run-0".into(),
        number: 1,
        planner: None,
        areas: None,
    });
    let steps = json!([call("finish", json!({"summary": "looked"}))]);
    assert!(run(&mut h, steps, s).1.is_empty(), "executor");
    assert_eq!(server.lines(), NOTHING);
    assert_eq!(answer(&server, &request), None);

    configure(&h, &server.endpoint, "share = false");
    assert_eq!(finish(&mut h), [event("answered", 1)]);
    assert!(answer(&server, &request).is_some());
}

#[test]
fn a_failure_does_not_change_the_end_of_a_run_and_is_not_tried_again() {
    let mut h = Harness::new();
    let server = Server::new();
    configure(&h, &server.endpoint, "");
    let installation = enrol(&h, &server);
    let target = format!("/v1/admin/installations/{installation}/revoke");
    let (status, _) = server.admin("POST", &target, "");
    assert!(status < 300, "{status}");
    assert_eq!(finish(&mut h), [event("refused", 0)]);
    assert_eq!(server.lines(), [PRESENCE, PRESENCE, LIST]);

    drop(server);
    assert_eq!(finish(&mut h), [event("unreachable", 0)]);

    let private = "private-text";
    open(&h).set_shared_installation(private).unwrap();
    assert_eq!(finish(&mut h), [event("local_failed", 0)]);
}

/// A model that holds its reply back until the worker has looked twice for requests.
struct LooksTwice<'a> {
    inner: FakeModel,
    server: &'a Server,
}

impl ModelProvider for LooksTwice<'_> {
    fn name(&self) -> &str {
        "looks-twice"
    }

    fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
        wait_for("no second look", || {
            (self.server.count(LIST) >= 2).then_some(())
        });
        self.inner.complete(request)
    }
}

#[test]
fn an_answer_that_failed_is_not_sent_again_by_the_run() {
    let mut h = Harness::new();
    let server = Server::new();
    configure(&h, &server.endpoint, "");
    let installation = enrol(&h, &server);
    let request = ask(&server, &installation, None);
    server.lose_answers.store(true, Ordering::Relaxed);
    let mut model = LooksTwice {
        inner: script(json!([call("finish", json!({"summary": "looked"}))])),
        server: &server,
    };
    let s = in_state_dir(&h);
    let report = h.start(&mut model, GoalContract::new(GOAL, 5, 60), s);
    assert_needs_review(&report, "looked");

    // Neither the next look of the worker nor the end of the run, which also looks, sends it.
    assert!(server.count(LIST) >= 3);
    assert_eq!(server.count(RESPOND), 1);
    assert_eq!(answer(&server, &request), None);
}
