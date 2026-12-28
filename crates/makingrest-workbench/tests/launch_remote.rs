//! `launch --remote` against an agent on loopback. The agent advertises no process list, as every
//! 2.0.6 agent does, so the output must say what it cannot know.
#![cfg(windows)]

use makingrest_control::FakeDesktop;
use makingrest_remote::log::read_records;
use makingrest_remote::{AgentServer, AgentServerConfig, BindMode, TlsIdentity, pair_now};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

/// Every request a remote launch may make. A 2.0.6 agent answers all of them.
const OPS_2_0_6: [&str; 4] = ["stage_begin", "stage_chunk", "stage_commit", "launch"];

fn launch_remote(home: &Path, exe: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
        .env("MAKINGREST_HOME", home)
        .args(["launch", "--remote", "--exe"])
        .arg(exe)
        .args(["--args", "/Q", "cmd"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

/// The only test in this file, because it sets this process's `MAKINGREST_HOME`.
#[test]
fn a_remote_launch_works_and_says_what_runs_there_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    // SAFETY: nothing else in this process is running yet.
    unsafe { std::env::set_var("MAKINGREST_HOME", &home) };

    // Prints nothing and ends at once with `/Q cmd`.
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let exe = dir.path().join("build").join("cheat.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::copy(PathBuf::from(system).join(r"System32\where.exe"), &exe).unwrap();
    let sha256 = makingrest_wbcore::BinaryId::of_file(&exe).unwrap().0;

    let staging = dir.path().join("staging");
    let log = dir.path().join("agent").join("agent.log");
    let config = AgentServerConfig {
        bind: BindMode::Loopback,
        port: 0,
        auto_confirm: true,
        staging_root: staging.clone(),
        pairing_path: dir.path().join("agent").join("pairing.json"),
        log_path: log.clone(),
        ..AgentServerConfig::new(TlsIdentity::generate("makingrest-agent").unwrap())
    };
    let (mut server, addr) =
        AgentServer::bind(config, Box::new(FakeDesktop::new(Vec::new()))).unwrap();

    let stop = AtomicBool::new(false);
    let (paired_requests, launches) = std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            /// Lets the agent end when an assertion fails here too.
            struct Stop<'a>(&'a AtomicBool);
            impl Drop for Stop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Relaxed);
                }
            }
            let _stop = Stop(&stop);
            pair_now(&format!("127.0.0.1:{}", addr.port())).unwrap();
            let paired_requests = read_records(&log).len();
            // The same build twice: no check is possible, so neither launch is refused.
            let launches = [launch_remote(&home, &exe), launch_remote(&home, &exe)];
            (paired_requests, launches)
        });
        server.serve_until(&stop);
        client.join().unwrap()
    });

    for launched in &launches {
        assert_eq!(launched["ok"], true);
        assert_eq!(launched["remote"], true);
        assert!(launched["pid"].as_u64().unwrap() > 0);
        assert_eq!(launched["sha256"], json!(sha256));
        let staged = staging.join(launched["exe"].as_str().unwrap());
        assert_eq!(
            makingrest_wbcore::BinaryId::of_file(&staged).unwrap().0,
            sha256
        );
        assert_eq!(launched["remote_instance_state"], "unknown");
        assert_eq!(launched["duplicate_check"], "unavailable");
        // Present and null: a missing key would not say that it is unknown.
        assert_eq!(launched.get("running_sha256"), Some(&Value::Null));
        // Empty lists would claim that a check found no other copy.
        assert_eq!(launched.get("already_running"), None);
        assert_eq!(launched.get("relaunched"), None);
    }
    assert_ne!(launches[0]["exe"], launches[1]["exe"]);

    let requests = &read_records(&log)[paired_requests..];
    assert_eq!(requests.iter().filter(|r| r.op == "launch").count(), 2);
    for request in requests {
        assert!(OPS_2_0_6.contains(&request.op.as_str()), "{request:?}");
        assert_eq!(request.result, "ok", "{request:?}");
    }
}
