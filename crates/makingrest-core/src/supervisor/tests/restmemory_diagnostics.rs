//! What the end of a run answers to a request for diagnostics, against the routes of the real
//! server on a loopback port.

use super::diagnostics::{Failures, MAX_BUNDLE, bundle};
use super::restmemory_share::{LIST, Server, configure, open};
use super::*;
use makingrest_memory::{RemoteRestMemory, Timeouts};
use makingrest_restmemory::PublicKey;

const RESPOND: &str = "POST /v1/diagnostics/respond";
const NOTHING: [&str; 0] = [];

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

/// The bundle that answered the request, or `None` when nothing did.
fn answer(server: &Server, request: &str) -> Option<String> {
    let target = format!("/v1/admin/diagnostics/{request}");
    let (status, found) = server.admin("GET", &target, "");
    if status != 200 {
        assert_eq!(found["error"], "response_not_found");
        return None;
    }
    let hex = found["bundle_hex"].as_str().unwrap();
    let byte = |at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap();
    let bytes = (0..hex.len()).step_by(2).map(byte).collect();
    Some(String::from_utf8(bytes).unwrap())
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
    let goal = GoalContract::new("private-goal", 5, 60);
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
fn a_bundle_has_the_public_schema_and_nothing_else() {
    let failures = Failures {
        safeguard: 1,
        provider_declined: 2,
        model: 3,
    };
    let private = "private-text".to_string();
    let outcome = Outcome::ModelFailed { message: private };
    let bytes = bundle(&[0xab; 32], &outcome, 4, failures);
    let expected = format!(
        r#"{{"schema":1,"run_hash":"{}","outcome":"model_failed","steps":4,"failures":{{"safeguard":1,"provider_declined":2,"model":3}}}}"#,
        "ab".repeat(32)
    );
    assert_eq!(String::from_utf8(bytes).unwrap(), expected);

    let most = Failures {
        safeguard: u32::MAX,
        provider_declined: u32::MAX,
        model: u32::MAX,
    };
    let last_text = "x".repeat(5000);
    let outcome = Outcome::ProviderDeclined { last_text };
    assert!(bundle(&[0xff; 32], &outcome, u32::MAX, most).len() <= MAX_BUNDLE);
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
    assert_eq!(server.lines(), [LIST, RESPOND]);
    let expected = format!(
        r#"{{"schema":1,"run_hash":"{}","outcome":"needs_review","steps":1,"failures":{{"safeguard":0,"provider_declined":0,"model":0}}}}"#,
        hash_of("run-1")
    );
    assert_eq!(answer(&server, &ours), Some(expected));
    assert_eq!(answer(&server, &other), None);

    // What is left is for another run.
    assert!(finish(&mut h).is_empty());
    assert_eq!(server.lines(), [LIST]);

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
        assert_eq!(server.lines(), [LIST, RESPOND]);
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
            json!({"path": "private-path.txt", "content": "private-content"})
        ),
        call("shell", json!({"command": "echo private-command"})),
        call("finish", json!({"summary": "private-summary"})),
    ]);
    let s = in_state_dir(&h);
    let (_, said) = run(&mut h, steps, s);
    assert_eq!(said.len(), 1);

    let saved = open(&h).shared_installation().unwrap().unwrap();
    let saved: Value = serde_json::from_str(&saved).unwrap();
    let token = saved["installation_token"].as_str().unwrap();
    let sent = answer(&server, &request).unwrap();
    for private in [
        "private",
        "run-1",
        "write_file",
        "shell",
        "echo",
        "fake",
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
        let sent: Value = serde_json::from_str(&answer(&server, &request).unwrap()).unwrap();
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
fn a_run_without_an_installation_makes_none() {
    let mut h = Harness::new();
    let server = Server::new();
    configure(&h, &server.endpoint, "");
    assert!(finish(&mut h).is_empty());
    assert!(!h.path("binary.db").exists());

    drop(open(&h));
    assert!(finish(&mut h).is_empty());
    assert_eq!(open(&h).shared_installation().unwrap(), None);
    assert_eq!(server.lines(), NOTHING);
}

#[test]
fn only_enabled_turns_it_off_and_not_share() {
    let mut h = Harness::new();
    let server = Server::new();
    let installation = enrol(&h, &server);
    let request = ask(&server, &installation, None);

    assert!(finish(&mut h).is_empty(), "no config");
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
    assert_eq!(server.lines(), [LIST]);

    drop(server);
    assert_eq!(finish(&mut h), [event("unreachable", 0)]);

    let private = "private-text";
    open(&h).set_shared_installation(private).unwrap();
    assert_eq!(finish(&mut h), [event("local_failed", 0)]);
}
