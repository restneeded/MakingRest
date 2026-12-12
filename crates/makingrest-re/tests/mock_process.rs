//! Starts the mock REA server as a real child process (this test program, run again
//! with an environment variable set) to check spawning, the handshake, restart after the
//! server dies, and clean shutdown.

use makingrest_re::mock::MockServer;
use makingrest_re::{McpClient, ReConfig, ReToolkit, ServerCommand};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const SERVE: &str = "MAKINGREST_RE_MOCK_SERVE";

fn main() {
    if std::env::var_os(SERVE).is_some() {
        MockServer::new(MockServer::sample_tools()).serve(std::io::stdin(), std::io::stdout());
        return;
    }
    let tests: [(&str, fn()); 2] = [
        ("a_spawned_server_answers_and_shuts_down", spawned_server),
        ("the_toolkit_restarts_a_server_that_died", restart),
    ];
    for (name, test) in tests {
        test();
        println!("test {name} ... ok");
    }
    println!("test result: ok. {} passed", tests.len());
}

fn server(dir: &std::path::Path) -> ServerCommand {
    ServerCommand {
        program: std::env::current_exe().unwrap(),
        args: Vec::new(),
        env: vec![(SERVE.into(), "1".into())],
        cwd: None,
        stderr_log: Some(dir.join("server.log")),
    }
}

fn never() -> bool {
    false
}

fn spawned_server() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = McpClient::spawn(&server(dir.path())).unwrap();
    client.initialize(Duration::from_secs(10), &never).unwrap();
    let tools = client.list_tools(Duration::from_secs(10), &never).unwrap();
    assert_eq!(tools.len(), MockServer::sample_tools().len());
    let echo = client
        .call_tool(
            "echo",
            json!({"text": "from a process"}),
            Duration::from_secs(10),
            &never,
        )
        .unwrap();
    assert_eq!(echo["content"][0]["text"], "from a process");
    assert!(client.alive());
    let started = Instant::now();
    client.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(!client.alive());
}

fn restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ReConfig::new(dir.path().join("scratch"));
    cfg.install_dir = dir.path().join("rea");
    cfg.server = Some(server(dir.path()));
    let kit = ReToolkit::new(cfg);
    let call = |name: &str, args: Value| {
        let out = kit.call(name, &args, dir.path(), &never);
        (out.ok, out.content)
    };
    let (ok, text) = call(
        "re_call",
        json!({"tool": "echo", "arguments": {"text": "one"}}),
    );
    assert!(ok, "{text}");
    assert_eq!(kit.stats().server_starts, 1);
    // The server exits mid call; the toolkit reports it, then starts a new one.
    let (ok, _) = call("re_call", json!({"tool": "exit"}));
    assert!(!ok);
    let (ok, text) = call(
        "re_call",
        json!({"tool": "echo", "arguments": {"text": "two"}}),
    );
    assert!(ok, "{text}");
    assert!(text.contains("two"));
    assert!(kit.stats().server_starts >= 2);
    kit.shutdown();
}
