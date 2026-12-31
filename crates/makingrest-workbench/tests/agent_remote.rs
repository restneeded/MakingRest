//! `agent pair|status|probe|approve|unpair` against an agent on loopback with a fake desktop,
//! and `agent copy` from a staged payload.
#![cfg(windows)]

use makingrest_control::{Action, Desktop, FakeDesktop, FakeWindow, Rect};
use makingrest_remote::log::read_records;
use makingrest_remote::{
    AGENT_EXE, AgentPairing, AgentServer, AgentServerConfig, BindMode, HarnessPairing, Op,
    PROTOCOL, RemoteDesktop, TlsIdentity,
};
use makingrest_wbcore::menu::sha256_hex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

const VERSION: &str = env!("CARGO_PKG_VERSION");

struct Env {
    dir: tempfile::TempDir,
    endpoint: String,
    server_fingerprint: String,
}

impl Env {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Runs the helper with nobody to answer a prompt. Returns its exit code, its JSON and
    /// what it wrote to stderr.
    fn run(&self, args: &[&str]) -> (i32, Value, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
            .args(args)
            .env("MAKINGREST_HOME", self.path("home"))
            .env("MAKINGREST_WORKBENCH_DIR", self.path("wb"))
            .env("MAKINGREST_ROOT", self.path("root"))
            .env_remove("MAKINGREST_RUN_ID")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("{args:?}: {e}\nstdout:\n{stdout}\nstderr:\n{stderr}"));
        (output.status.code().unwrap_or(-1), value, stderr)
    }

    fn ok(&self, args: &[&str]) -> Value {
        let (exit, value, stderr) = self.run(args);
        assert_eq!(exit, 0, "{args:?}: {value}\n{stderr}");
        value
    }

    fn harness_file(&self, device_id: &str) -> PathBuf {
        self.path("home")
            .join("remote")
            .join(format!("{device_id}.json"))
    }

    fn agent_file(&self) -> PathBuf {
        self.path("agent").join("pairing.json")
    }

    /// One request from this harness on its own connection, as another command would make it.
    fn request(&self, op: Op) -> Result<Value, String> {
        let desktop = RemoteDesktop::connect_stored(None).unwrap();
        desktop.request(op).map_err(|e| e.code)
    }
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> T {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Copies to a folder, and to a file whose folder does not exist yet.
fn copies_the_staged_agent(env: &Env) {
    let payload = env.path("root").join("payload");
    let source = payload.join("bin").join(AGENT_EXE);
    let bytes = b"stand-in agent program";
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, bytes).unwrap();
    let pins = env.path("pins.toml");
    std::fs::write(
        &pins,
        format!(
            r#"
schema = 1
payload_revision = 1
[entries.makingrest-agent]
version = "9.8.7"
protocol = {PROTOCOL}
kind = "file"
path = "bin/{AGENT_EXE}"
entry = "bin/{AGENT_EXE}"
"#
        ),
    )
    .unwrap();
    env.ok(&[
        "payload",
        "manifest",
        "--pins",
        pins.to_str().unwrap(),
        "--stage",
        payload.to_str().unwrap(),
        "--out",
        payload.join("manifest.json").to_str().unwrap(),
    ]);

    let folder = env.path("usb");
    std::fs::create_dir_all(&folder).unwrap();
    let file = env.path("new folder").join("renamed.exe");
    for (flag, dest, copy) in [
        ("--dest", &folder, &folder.join(AGENT_EXE)),
        ("--to", &file, &file),
    ] {
        let value = env.ok(&["agent", "copy", flag, dest.to_str().unwrap()]);
        assert_eq!(value["ok"], true);
        assert_eq!(value["path"], json!(copy));
        let from = PathBuf::from(value["source"].as_str().unwrap());
        assert_eq!(from.canonicalize().unwrap(), source.canonicalize().unwrap());
        assert_eq!(value["version"], "9.8.7");
        assert_eq!(value["protocol"], PROTOCOL);
        assert_eq!(value["sha256"], json!(sha256_hex(bytes)));
        assert_eq!(value["bytes"], bytes.len());
        assert_eq!(std::fs::read(copy).unwrap(), bytes);
    }
}

fn status_says_the_agent_waits_for_pairing(env: &Env) {
    let value = env.ok(&["agent", "status", "--endpoint", &env.endpoint]);
    assert_eq!(value["paired"], false);
    assert_eq!(value["reachable"], true);
    assert_eq!(value["awaiting_pairing"], true);
    assert_eq!(value["endpoint"], json!(env.endpoint));
    assert_eq!(value["agent_version"], VERSION);
    assert_eq!(value["identity_changed"], false);
    assert_eq!(value["failure"]["code"], "AgentUnpaired");
}

/// Pairs, checks that both sides stored the same pairing, and returns its device id.
fn pairs(env: &Env, extra: &[&str]) -> String {
    let args = [&["agent", "pair", "--endpoint", &env.endpoint], extra].concat();
    let (exit, value, stderr) = env.run(&args);
    assert_eq!(exit, 0, "{value}\n{stderr}");
    assert_eq!(value["ok"], true);
    assert_eq!(value["endpoint"], json!(env.endpoint));
    assert_eq!(value["agent_version"], VERSION);
    assert_eq!(value["protocol"], PROTOCOL);
    assert_eq!(value["server_fingerprint"], json!(env.server_fingerprint));
    let code = value["code"].as_str().unwrap();
    assert!(
        code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()),
        "{code}"
    );
    assert!(stderr.contains(&format!("pair code {code}")), "{stderr}");
    assert_eq!(
        stderr.contains("confirming automatically"),
        !extra.contains(&"--yes"),
        "{stderr}"
    );

    let device_id = value["device_id"].as_str().unwrap().to_string();
    let harness: HarnessPairing = read(&env.harness_file(&device_id));
    let agent: AgentPairing = read(&env.agent_file());
    assert_eq!(harness.device_id, device_id);
    assert_eq!(agent.device_id, device_id);
    assert_eq!(harness.server_fingerprint, env.server_fingerprint);
    assert_eq!(agent.server_fingerprint, env.server_fingerprint);
    for stored in [harness.client_fingerprint, agent.client_fingerprint] {
        assert_eq!(value["client_fingerprint"], json!(stored));
    }
    device_id
}

fn status_and_probe_report_the_paired_agent(env: &Env, device_id: &str) {
    let expected = json!({
        "paired": true,
        "reachable": true,
        "device_id": device_id,
        "agent_version": VERSION,
        "protocol": PROTOCOL,
        "stale": false,
    });
    // With and without an endpoint: the stored one is used when none is given.
    for endpoint in [&[][..], &["--endpoint", &env.endpoint]] {
        assert_eq!(env.ok(&[&["agent", "probe"], endpoint].concat()), expected);
        assert_eq!(
            env.ok(&[&["agent", "status"], endpoint].concat()),
            json!({
                "ok": true,
                "installed": true,
                "paired": true,
                "reachable": true,
                "endpoint": env.endpoint,
                "device_id": device_id,
                "status": expected,
            })
        );
    }
}

/// Approving does nothing to the desktop itself. It lets later requests act on that window,
/// and on no other.
fn approve_lets_input_reach_only_that_window(env: &Env) {
    let focus = |window| env.request(Op::Focus { window });
    let type_text = |text: &str| {
        let action = Action::TypeText { text: text.into() };
        env.request(Op::Perform { action })
    };
    assert_eq!(focus(20), Err("ApprovalRequired".into()));
    assert_eq!(type_text("too early"), Err("ApprovalRequired".into()));

    let value = env.ok(&["agent", "approve", "--window", "20"]);
    assert_eq!(
        value,
        json!({"ok": true, "approved": {"approved_window": 20}})
    );
    assert_eq!(focus(10), Err("OutsideApprovedWindow".into()));
    focus(20).unwrap();
    type_text("approved").unwrap();

    // A window that is not there is refused, and the approval stays where it was.
    let (exit, value, _) = env.run(&["agent", "approve", "--window", "99"]);
    assert_eq!((exit, &value["code"]), (1, &json!("WindowNotFound")));
    focus(20).unwrap();
}

fn unpair_forgets_the_pairing_on_both_sides(env: &Env, device_id: &str) {
    let value = env.ok(&["agent", "unpair"]);
    assert_eq!(value, json!({"ok": true, "unpaired": true}));
    assert!(!env.harness_file(device_id).exists());
    assert!(!env.agent_file().exists());

    let value = env.ok(&["agent", "status"]);
    assert_eq!(value["installed"], false);
    assert_eq!(value["paired"], false);
    assert_eq!(value["failure"]["code"], "AgentUnpaired");
    status_says_the_agent_waits_for_pairing(env);
}

/// The only test in this file, because it sets this process's `MAKINGREST_HOME`.
#[test]
fn agent_commands_work_against_a_paired_agent() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    // SAFETY: nothing else in this process is running yet.
    unsafe { std::env::set_var("MAKINGREST_HOME", &home) };

    let mut desktop = FakeDesktop::new(vec![
        FakeWindow::new(10, "Other", Rect::new(0, 0, 400, 300)),
        FakeWindow::new(20, "Game", Rect::new(500, 0, 400, 300)),
    ]);
    let identity = TlsIdentity::generate("makingrest-agent").unwrap();
    let server_fingerprint = identity.fingerprint.clone();
    let agent = dir.path().join("agent");
    let log = agent.join("agent.log");
    let config = AgentServerConfig {
        bind: BindMode::Loopback,
        port: 0,
        auto_confirm: true,
        staging_root: dir.path().join("staging"),
        pairing_path: agent.join("pairing.json"),
        log_path: log.clone(),
        ..AgentServerConfig::new(identity)
    };
    let (mut server, addr) = AgentServer::bind(config, Box::new(desktop.clone())).unwrap();
    let env = Env {
        dir,
        endpoint: format!("127.0.0.1:{}", addr.port()),
        server_fingerprint,
    };

    let stop = AtomicBool::new(false);
    let device_id = std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            /// Lets the agent end when an assertion fails here too.
            struct Stop<'a>(&'a AtomicBool);
            impl Drop for Stop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Relaxed);
                }
            }
            let _stop = Stop(&stop);
            copies_the_staged_agent(&env);
            status_says_the_agent_waits_for_pairing(&env);
            let device_id = pairs(&env, &["--yes", "--timeout", "30s"]);
            status_and_probe_report_the_paired_agent(&env, &device_id);
            approve_lets_input_reach_only_that_window(&env);
            unpair_forgets_the_pairing_on_both_sides(&env, &device_id);

            // Without a terminal there is no prompt, and the old approval is gone.
            pairs(&env, &[]);
            assert_eq!(
                env.request(Op::Focus { window: 20 }),
                Err("ApprovalRequired".into())
            );
            env.ok(&["agent", "unpair", "--endpoint", &env.endpoint]);
            device_id
        });
        server.serve_until(&stop);
        client.join().unwrap()
    });

    // Only what was approved reached the desktop.
    assert_eq!(
        desktop.actions(),
        [Action::TypeText {
            text: "approved".into()
        }]
    );
    assert_eq!(desktop.foreground().unwrap(), Some(20));
    assert_eq!(desktop.text_of(20), "approved");
    assert_eq!(desktop.text_of(10), "");
    assert!(!server.is_paired());

    let records = read_records(&log);
    let approvals: Vec<_> = records
        .iter()
        .filter(|r| r.op == "approve_window")
        .map(|r| (r.device_id.as_deref(), r.window_id, r.result.as_str()))
        .collect();
    let device = Some(device_id.as_str());
    assert_eq!(
        approvals,
        [
            (device, Some(20), "ok"),
            (device, Some(99), "WindowNotFound")
        ]
    );
    let unpairs = records.iter().filter(|r| r.op == "unpair");
    assert_eq!(unpairs.map(|r| &r.result).collect::<Vec<_>>(), ["ok", "ok"]);
}
