//! Memory commands open the target through the provider the session selected. The bridge is
//! the access crate's fake one, which serves 64 bytes at 0x1000.
#![cfg(windows)]

#[path = "support/envelope_check.rs"]
mod envelope_check;

use envelope_check::assert_error;
use makingrest_wbcore::provider::BRIDGE_ENV;
use makingrest_wbcore::{ProviderId, WorkbenchSession};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Lies in this test's own memory, which a process handle can read.
static MARKER: u32 = 0x5EED_CAFE;

fn fake_bridge() -> PathBuf {
    let helper = Path::new(env!("CARGO_BIN_EXE_makingrest-wb"));
    let path = helper.with_file_name("makingrest-target-fixture.exe");
    assert!(path.is_file(), "build the workspace first: {path:?}");
    path
}

struct Env {
    dir: tempfile::TempDir,
    bridge: Option<String>,
}

impl Env {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            bridge: None,
        }
    }

    /// Configures the fake bridge. It writes each request it gets to `requests`.
    fn with_bridge(mode: &str) -> Self {
        let mut env = Self::new();
        std::fs::write(env.requests_path(), "").unwrap();
        let bridge = json!({
            "executable": fake_bridge(),
            "args": ["bridge", mode, env.requests_path()],
            "timeout_ms": 20_000,
        });
        env.bridge = Some(bridge.to_string());
        env
    }

    fn requests_path(&self) -> PathBuf {
        self.dir.path().join("requests")
    }

    fn requests(&self) -> String {
        std::fs::read_to_string(self.requests_path()).unwrap()
    }

    fn session_path(&self) -> PathBuf {
        self.dir.path().join("session.json")
    }

    /// Starts a session on this test's own process, so a fallback to it would succeed.
    fn init_session(&self) {
        let (exit, value) = self.wb(&["session", "init", "--pid", &pid()]);
        assert_eq!(exit, 0, "{value}");
    }

    fn change_session(&self, change: impl FnOnce(&mut WorkbenchSession)) {
        let mut session = WorkbenchSession::load(&self.session_path())
            .unwrap()
            .unwrap();
        change(&mut session);
        session.save(&self.session_path()).unwrap();
    }

    fn select_bridge(&self) {
        self.init_session();
        self.change_session(|s| s.select_provider(ProviderId::ConfiguredBridge).unwrap());
    }

    fn wb(&self, args: &[&str]) -> (i32, Value) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"));
        command
            .args(args)
            .env("MAKINGREST_HOME", self.dir.path())
            .env("MAKINGREST_WORKBENCH_DIR", self.dir.path())
            .env("MAKINGREST_DB", self.dir.path().join("binary.db"))
            .env_remove("MAKINGREST_DMA_ROOT")
            .env_remove("MAKINGREST_RUN_ID")
            .env_remove(BRIDGE_ENV);
        if let Some(bridge) = &self.bridge {
            command.env(BRIDGE_ENV, bridge);
        }
        let out = command.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{args:?}: {e}: {text}"));
        (out.status.code().unwrap(), value)
    }

    fn read(&self, address: &str, root: &str) -> (i32, Value) {
        self.wb(&[
            "mem",
            "read",
            "--pid",
            &pid(),
            "--addr",
            address,
            "--root",
            root,
        ])
    }

    #[track_caller]
    fn reads_marker(&self) {
        let (exit, value) = self.read(&marker(), "auto");
        assert_eq!(exit, 0, "{value}");
        assert_eq!(value["value"], MARKER, "{value}");
    }

    /// Reads memory a process handle could read, and expects the provider to fail instead.
    #[track_caller]
    fn fails(&self, code: &str) -> Value {
        let (exit, value) = self.read(&marker(), "auto");
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
        value["attempts"].clone()
    }
}

fn pid() -> String {
    std::process::id().to_string()
}

fn marker() -> String {
    format!("0x{:x}", &raw const MARKER as usize)
}

fn attempt(provider: &str, stage: &str, outcome: &str) -> Value {
    json!({"provider": provider, "stage": stage, "outcome": outcome})
}

#[test]
fn a_selected_bridge_serves_every_local_root() {
    let env = Env::with_bridge("ok");
    env.select_bridge();
    for root in ["auto", "process"] {
        let (exit, value) = env.read("0x1000", root);
        assert_eq!(exit, 0, "{value}");
        assert_eq!(value["value"], 0x0302_0100, "{value}");
    }
    assert!(env.requests().contains("read"));
}

#[test]
fn without_a_selection_the_process_is_used_even_with_a_bridge_configured() {
    let env = Env::with_bridge("ok");
    env.reads_marker();

    // As a session saved before providers existed.
    env.init_session();
    let text = std::fs::read_to_string(env.session_path()).unwrap();
    assert!(!text.contains("providers"), "{text}");
    env.reads_marker();
    assert_eq!(env.requests(), "");
}

#[test]
fn a_selection_does_not_pass_to_another_process() {
    let env = Env::with_bridge("ok");
    env.select_bridge();
    // The same pid, but the session's process started at another time.
    env.change_session(|s| {
        let other = s.process.as_ref().unwrap().start_time.unwrap() - 1;
        s.process.as_mut().unwrap().start_time = Some(other);
        s.providers[0].start_time = Some(other);
        assert_eq!(s.selected_provider(), Some(ProviderId::ConfiguredBridge));
    });
    env.reads_marker();
    // Another pid.
    env.change_session(|s| {
        s.process.as_mut().unwrap().pid += 1;
        s.providers[0].pid += 1;
        assert_eq!(s.selected_provider(), Some(ProviderId::ConfiguredBridge));
    });
    env.reads_marker();
    assert_eq!(env.requests(), "");
}

#[test]
fn a_failed_bridge_is_reported_with_its_attempts_and_never_replaced() {
    let bridge = |stage, outcome| attempt("configured_bridge", stage, outcome);

    for (mode, code) in [
        ("refuse", "BridgeFailed"),
        ("exit", "BridgeClosed"),
        ("old-version", "BridgeVersionMismatch"),
    ] {
        let env = Env::with_bridge(mode);
        env.select_bridge();
        assert_eq!(
            env.fails(code),
            json!([
                bridge("configure", "succeeded"),
                bridge("open", "succeeded"),
                bridge("handshake", "failed"),
            ])
        );
    }

    let mut env = Env::new();
    env.select_bridge();
    assert_eq!(
        env.fails("BridgeNotConfigured"),
        json!([bridge("configure", "not_configured")])
    );
    let missing = env.dir.path().join("missing.exe");
    env.bridge = Some(json!({"executable": missing}).to_string());
    assert_eq!(
        env.fails("BridgeStartFailed"),
        json!([bridge("configure", "succeeded"), bridge("open", "failed")])
    );
    env.bridge = Some("{".into());
    assert_eq!(
        env.fails("BridgeConfigInvalid"),
        json!([bridge("configure", "failed")])
    );
}

#[test]
fn a_process_that_cannot_be_opened_is_reported_with_its_attempt() {
    let env = Env::new();
    // Windows process IDs are multiples of four.
    let (exit, value) = env.wb(&["mem", "read", "--pid", "4294967295", "--addr", "0x10"]);
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    assert_eq!(
        value["attempts"],
        json!([attempt("process", "open", "failed")])
    );
}

#[test]
fn explicit_dma_ignores_the_selection() {
    let env = Env::with_bridge("ok");
    env.select_bridge();
    let (exit, value) = env.read("0x1000", "dma");
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    assert_eq!(value["code"], "DmaUnavailable");
    assert!(value.get("attempts").is_none(), "{value}");

    // A stand-in for a MemProcFS mount.
    let mount = env.dir.path().join("mount");
    let process = mount.join("pid").join(pid());
    std::fs::create_dir_all(&process).unwrap();
    std::fs::write(process.join("memory.pmem"), vec![0xAB; 0x2000]).unwrap();
    let (exit, value) = env.wb(&[
        "mem",
        "read",
        "--pid",
        &pid(),
        "--addr",
        "0x1000",
        "--root",
        "dma",
        "--dma-root",
        mount.to_str().unwrap(),
    ]);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["value"], 0xABAB_ABABu32, "{value}");
    assert_eq!(env.requests(), "");
}
