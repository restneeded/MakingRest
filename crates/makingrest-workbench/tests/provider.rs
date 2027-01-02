//! Memory commands open the target through the provider the session selected. The bridge is
//! the access crate's fake one, which serves 64 bytes at 0x1000.
#![cfg(windows)]

#[path = "support/envelope_check.rs"]
mod envelope_check;
#[path = "../../makingrest-access/tests/support/unity_memory.rs"]
mod unity_memory;

use envelope_check::{assert_error, assert_failed_result, assert_only_envelopes};
use makingrest_access::unity::inspect_managed_object;
use makingrest_access::{
    MemoryAccess, ModuleInfo, ProcessRoot, Region, RootInfo, Tape, managed_paths,
};
use makingrest_bindb::{BinaryDb, FactWrite};
use makingrest_wbcore::provider::BRIDGE_ENV;
use makingrest_wbcore::runtime_driver::RUNTIME_DRIVER_ENV;
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{
    BinaryId, Confidence, FactStatus, Mode, ProviderId, Source, WbResult, WorkbenchSession,
};
use serde_json::{Value, json};
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;
use unity_memory::{
    BASE, ENTRY_CLASS, ENTRY_OBJECT, FAMILY_SCENE_PATH, GOM, GOM_POINTER, GOM_RVA, NATIVE,
    UnityMemory, VIEW,
};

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
    runtime_driver: Option<String>,
}

impl Env {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            bridge: None,
            runtime_driver: None,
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

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"));
        command
            .args(args)
            .env("MAKINGREST_HOME", self.dir.path())
            .env("MAKINGREST_WORKBENCH_DIR", self.dir.path())
            .env("MAKINGREST_DB", self.dir.path().join("binary.db"))
            .env_remove("MAKINGREST_DMA_ROOT")
            .env_remove("MAKINGREST_RUN_ID")
            .env_remove(BRIDGE_ENV)
            .env_remove(RUNTIME_DRIVER_ENV);
        if let Some(bridge) = &self.bridge {
            command.env(BRIDGE_ENV, bridge);
        }
        if let Some(driver) = &self.runtime_driver {
            command.env(RUNTIME_DRIVER_ENV, driver);
        }
        command
    }

    fn wb(&self, args: &[&str]) -> (i32, Value) {
        let out = self.command(args).output().unwrap();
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
fn ironshield_session_init_selects_the_stream_acquisition_bridge() {
    let mut env = Env::with_bridge("ok");
    env.runtime_driver = Some("ironshield".into());
    env.init_session();
    let session = WorkbenchSession::load(&env.session_path())
        .unwrap()
        .unwrap();
    assert_eq!(
        session.selected_provider(),
        Some(ProviderId::ConfiguredBridge)
    );
    let (exit, value) = env.read("0x1000", "auto");
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["value"], 0x0302_0100, "{value}");
    assert!(env.requests().contains("read"));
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

const BRIDGE: &str = "configured_bridge";

impl Env {
    /// Makes the session's executable a file that the fake bridge lists as loaded at 0x1000.
    /// With `stamp` 7 it is what the bridge's `image` and `scene` modes have in memory.
    fn use_image(&self, stamp: u8) -> PathBuf {
        let mut image = vec![0; 128];
        image[..2].copy_from_slice(b"MZ");
        image[60] = 64;
        image[64..68].copy_from_slice(b"PE\0\0");
        image[68..88].fill(stamp);
        let path = self.dir.path().join("game.exe");
        std::fs::write(&path, &image).unwrap();
        self.change_session(|s| {
            let binary = s.binary.as_mut().unwrap();
            binary.path = path.to_str().unwrap().into();
            binary.sha256 = BinaryId::of_bytes(&image).0;
        });
        path
    }

    #[track_caller]
    fn probe(&self, provider: &str) -> Value {
        let (exit, value) = self.wb(&["backend", "probe", "--provider", provider]);
        assert_eq!(exit, 0, "{value}");
        assert_only_envelopes(&value);
        value
    }

    #[track_caller]
    fn probe_fails(&self, code: &str) -> Value {
        let (exit, value) = self.wb(&["backend", "probe", "--provider", BRIDGE]);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
        value["attempts"].clone()
    }

    #[track_caller]
    fn status(&self) -> Value {
        let (exit, value) = self.wb(&["backend", "status"]);
        assert_eq!(exit, 0, "{value}");
        assert_only_envelopes(&value);
        value
    }
}

#[test]
fn backend_status_starts_nothing_and_changes_nothing() {
    let env = Env::with_bridge("ok");
    let (exit, value) = env.wb(&["backend", "status"]);
    assert_eq!((exit, &value["code"]), (1, &json!("SessionMissing")));

    env.select_bridge();
    // Status has no use for a running process either.
    env.change_session(|s| {
        s.process.as_mut().unwrap().pid = u32::MAX;
        s.providers[0].pid = u32::MAX;
    });
    let before = std::fs::read(env.session_path()).unwrap();
    let value = env.status();
    assert_eq!(value["selected"], BRIDGE);
    assert_eq!(value["active"], BRIDGE);
    assert_eq!(value["last_attempt"], Value::Null);
    assert_eq!(
        value["providers"],
        json!([
            {"provider": "process", "status": "unprobed"},
            {"provider": BRIDGE, "status": "unprobed"},
        ])
    );
    assert_eq!(env.requests(), "");
    assert_eq!(std::fs::read(env.session_path()).unwrap(), before);
}

#[test]
fn backend_status_checks_the_bridge_settings_without_using_them() {
    let mut env = Env::new();
    env.init_session();
    let value = env.status();
    assert_eq!(value["selected"], Value::Null);
    assert_eq!(value["active"], "process");
    assert_eq!(value["providers"][1]["status"], "not_configured");
    env.probe_fails("BridgeNotConfigured");

    for bad in ["{", r#"{"executable":"relative.exe"}"#] {
        env.bridge = Some(bad.into());
        let bridge = env.status()["providers"][1].clone();
        assert_eq!(bridge["status"], "failed");
        assert_eq!(bridge["failure"]["code"], "BridgeConfigInvalid");
        assert_eq!(
            env.probe_fails("BridgeConfigInvalid"),
            json!([attempt(BRIDGE, "configure", "failed")])
        );
    }
    // Once the settings are corrected, the failure they caused no longer counts.
    env.bridge = Some(json!({"executable": fake_bridge()}).to_string());
    assert_eq!(env.status()["providers"][1]["status"], "unprobed");
}

#[test]
fn known_bytes_validate_the_process_without_selecting_it() {
    let env = Env::with_bridge("ok");
    env.init_session();
    let (exit, value) = env.wb(&["backend", "probe"]);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["provider"], "process");
    assert_eq!(value["status"], "validated");
    assert_eq!(value["selected"], Value::Null);
    assert_eq!(value["known_bytes"]["len"], 24);
    assert_eq!(
        value["attempts"],
        json!([
            attempt("process", "open", "succeeded"),
            attempt("process", "read", "succeeded"),
        ])
    );
    let value = env.status();
    assert_eq!(value["selected"], Value::Null);
    assert_eq!(value["providers"][0]["status"], "validated");
    assert_eq!(value["providers"][1]["status"], "unprobed");
    assert_eq!(env.requests(), "");
}

#[test]
fn known_bytes_validate_the_bridge_without_selecting_it() {
    let env = Env::with_bridge("image");
    env.init_session();
    env.use_image(7);
    env.change_session(|s| s.select_provider(ProviderId::Process).unwrap());
    let value = env.probe("bridge");
    assert_eq!(value["provider"], BRIDGE);
    assert_eq!(value["status"], "validated");
    assert_eq!(value["known_bytes"]["address"], "0x1040");
    assert!(!env.requests().contains("write"));
    let value = env.status();
    assert_eq!(value["selected"], "process");
    assert_eq!(value["providers"][1]["status"], "validated");
    assert_eq!(value["last_attempt"], attempt(BRIDGE, "read", "succeeded"));
}

#[test]
fn a_failed_probe_reports_and_records_its_attempts_and_keeps_the_selection() {
    for (mode, stamp, code, stage) in [
        ("refuse", 7, "BridgeFailed", "handshake"),
        ("service-only", 7, "ReadFailed", "read"),
        ("image", 8, "KnownBytesMismatch", "read"),
    ] {
        let env = Env::with_bridge(mode);
        env.init_session();
        env.use_image(stamp);
        env.change_session(|s| s.select_provider(ProviderId::ConfiguredBridge).unwrap());
        let attempts = env.probe_fails(code);
        let last = attempts.as_array().unwrap().last().unwrap();
        assert_eq!(last, &attempt(BRIDGE, stage, "failed"), "{mode}");
        assert_eq!(attempts[0], attempt(BRIDGE, "configure", "succeeded"));

        let value = env.status();
        assert_eq!(value["selected"], BRIDGE);
        assert_eq!(&value["last_attempt"], last);
        assert_eq!(value["providers"][0]["status"], "unprobed");
        assert_eq!(value["providers"][1]["status"], "failed");
        assert_eq!(value["providers"][1]["failure"]["code"], code);
    }
}

#[test]
fn without_known_bytes_a_provider_stays_unprobed_and_is_not_read() {
    #[track_caller]
    fn inconclusive(env: &Env, provider: &str, code: &str) {
        let value = env.probe(provider);
        assert_eq!(value["status"], "unprobed", "{value}");
        assert_eq!(value["failure"]["code"], code, "{value}");
        assert!(value.get("known_bytes").is_none(), "{value}");
        let value = env.status();
        assert_ne!(value["last_attempt"]["stage"], "read", "{value}");
        for provider in value["providers"].as_array().unwrap() {
            assert_eq!(provider["status"], "unprobed", "{value}");
        }
        assert!(!env.requests().contains("read"));
    }

    // The bridge cannot say where the executable is loaded.
    let env = Env::with_bridge("no-lists");
    env.init_session();
    env.use_image(7);
    inconclusive(&env, BRIDGE, "Unsupported");

    let env = Env::with_bridge("image");
    env.init_session();
    // The bridge does not list this test's own executable.
    inconclusive(&env, BRIDGE, "ModuleNotFound");
    let path = env.use_image(7);
    std::fs::write(&path, "an update").unwrap();
    inconclusive(&env, BRIDGE, "BinaryChanged");
    env.change_session(|s| s.binary = None);
    inconclusive(&env, BRIDGE, "KnownBytesUnavailable");
    inconclusive(&env, "process", "KnownBytesUnavailable");
}

#[test]
fn a_probe_needs_the_process_the_session_recorded() {
    let env = Env::with_bridge("image");
    env.init_session();
    env.change_session(|s| *s.process.as_mut().unwrap().start_time.as_mut().unwrap() -= 1);
    let (exit, value) = env.wb(&["backend", "probe", "--provider", BRIDGE]);
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    assert_eq!(value["code"], "SessionProcessChanged");
    assert_eq!(env.requests(), "");
}

impl Env {
    #[track_caller]
    fn select(&self, provider: &str) -> Value {
        let (exit, value) = self.wb(&["backend", "select", provider]);
        assert_eq!(exit, 0, "{value}");
        assert_only_envelopes(&value);
        value
    }

    #[track_caller]
    fn start(&self) -> Value {
        let (exit, value) = self.wb(&["backend", "start"]);
        assert_eq!(exit, 0, "{value}");
        assert_only_envelopes(&value);
        value
    }

    #[track_caller]
    fn start_fails(&self, code: &str) -> Value {
        let (exit, value) = self.wb(&["backend", "start"]);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
        value["attempts"].clone()
    }
}

#[test]
fn selecting_a_provider_starts_nothing_and_claims_nothing() {
    let mut env = Env::with_bridge("image");
    let (exit, value) = env.wb(&["backend", "select", BRIDGE]);
    assert_eq!((exit, &value["code"]), (1, &json!("SessionMissing")));

    env.init_session();
    env.use_image(7);
    let value = env.select("bridge");
    assert_eq!(value["selected"], BRIDGE);
    assert_eq!(value["status"], "unprobed");
    assert_eq!(env.requests(), "");
    let value = env.status();
    assert_eq!(value["selected"], BRIDGE);
    assert_eq!(value["last_attempt"], Value::Null);
    assert_eq!(value["providers"][1]["status"], "unprobed");

    // A choice is saved even when it cannot work yet.
    env.select("process");
    env.bridge = None;
    assert_eq!(env.select(BRIDGE)["status"], "not_configured");
    assert_eq!(env.status()["selected"], BRIDGE);

    // DMA is a mode, so it cannot be chosen here.
    let (exit, value) = env.wb(&["backend", "select", "dma"]);
    assert_eq!(exit, 2, "{value}");
    assert_error(&value);
    assert_eq!(env.status()["selected"], BRIDGE);
}

#[test]
fn starting_the_selected_bridge_makes_it_ready_once_known_bytes_match() {
    let env = Env::with_bridge("image");
    env.init_session();
    env.use_image(7);
    env.select(BRIDGE);
    let value = env.start();
    assert_eq!(value["provider"], BRIDGE);
    assert_eq!(value["ready"], true);
    assert_eq!(value["status"], "validated");
    assert_eq!(value["known_bytes"]["address"], "0x1040");
    assert!(!env.requests().contains("write"));

    let value = env.status();
    assert_eq!(value["selected"], BRIDGE);
    assert_eq!(value["providers"][1]["status"], "validated");
    assert_eq!(value["last_attempt"], attempt(BRIDGE, "read", "succeeded"));
}

impl Env {
    fn configure_args(&self, executable: &str, mode: &str) -> (i32, Value) {
        let requests = self.requests_path();
        self.wb(&[
            "backend",
            "configure",
            "--executable",
            executable,
            "--arg",
            "bridge",
            "--arg",
            mode,
            "--arg",
            requests.to_str().unwrap(),
        ])
    }

    /// Saves the fake bridge in `mode` for the run with `backend configure`.
    #[track_caller]
    fn configure(&self, mode: &str) -> Value {
        let (exit, value) = self.configure_args(fake_bridge().to_str().unwrap(), mode);
        assert_eq!(exit, 0, "{value}");
        assert_only_envelopes(&value);
        value
    }
}

#[test]
fn a_configured_bridge_is_selected_and_started_without_the_environment() {
    let env = Env::new();
    std::fs::write(env.requests_path(), "").unwrap();
    let (exit, value) = env.configure_args(fake_bridge().to_str().unwrap(), "image");
    assert_eq!((exit, &value["code"]), (1, &json!("SessionMissing")));

    env.init_session();
    env.use_image(7);
    assert_eq!(env.status()["providers"][1]["status"], "not_configured");
    let value = env.configure("image");
    assert_eq!(value["provider"], BRIDGE);
    assert_eq!(value["status"], "unprobed");
    assert_eq!(value["selected"], Value::Null);
    assert_eq!(
        value["next"],
        "makingrest-wb backend select configured_bridge"
    );
    // The arguments are counted, never shown.
    assert_eq!(value["args"], 3);
    assert!(!value.to_string().contains("requests"), "{value}");
    assert!(Path::new(value["path"].as_str().unwrap()).is_file());
    // Configuring starts nothing and selects nothing.
    assert_eq!(env.requests(), "");
    assert_eq!(env.status()["selected"], Value::Null);
    assert_eq!(env.status()["providers"][1]["status"], "unprobed");

    env.select(BRIDGE);
    let value = env.start();
    assert_eq!(value["provider"], BRIDGE);
    assert_eq!(value["ready"], true);
    assert_eq!(value["status"], "validated");
    assert!(!env.requests().is_empty());
}

#[test]
fn the_configured_bridge_takes_the_place_of_the_one_the_run_was_given() {
    // A bridge the run was given that refuses, and one with settings that are not valid.
    let mut env = Env::with_bridge("refuse");
    env.init_session();
    env.use_image(7);
    env.select(BRIDGE);
    env.start_fails("BridgeFailed");
    let path = PathBuf::from(env.configure("image")["path"].as_str().unwrap());
    assert_eq!(env.start()["ready"], true);
    env.bridge = Some("{".into());
    assert_eq!(env.start()["ready"], true);
    assert_eq!(env.status()["providers"][1]["status"], "validated");

    // Settings saved for the run that cannot be read are reported, and the ones the run
    // was given are not used in their place.
    env.bridge = Some(json!({"executable": fake_bridge()}).to_string());
    std::fs::write(&path, "{").unwrap();
    let bridge = env.status()["providers"][1].clone();
    assert_eq!(bridge["status"], "failed");
    assert_eq!(bridge["failure"]["code"], "BridgeConfigInvalid");
    assert!(
        bridge["failure"]["fix"]
            .as_str()
            .unwrap()
            .contains("backend configure"),
        "{bridge}"
    );
    assert_eq!(
        env.start_fails("BridgeConfigInvalid"),
        json!([attempt(BRIDGE, "configure", "failed")])
    );
}

#[test]
fn configure_refuses_bridge_settings_that_are_not_valid() {
    let env = Env::new();
    env.init_session();
    let batch = env.dir.path().join("bridge.cmd");
    for executable in ["bridge.exe", batch.to_str().unwrap()] {
        let (exit, value) = env.configure_args(executable, "image");
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], "BridgeConfigInvalid", "{value}");
    }
    assert!(!env.dir.path().join("bridge.json").exists());
    assert_eq!(env.status()["providers"][1]["status"], "not_configured");
}

#[test]
fn a_probe_takes_the_provider_by_name_or_option() {
    let env = Env::with_bridge("image");
    env.init_session();
    env.use_image(7);
    for args in [
        &["backend", "probe", BRIDGE][..],
        &["backend", "probe", "bridge"],
        &["backend", "probe", "--provider", BRIDGE],
    ] {
        let (exit, value) = env.wb(args);
        assert_eq!(exit, 0, "{args:?}: {value}");
        assert_eq!(value["provider"], BRIDGE, "{args:?}");
        assert_eq!(value["status"], "validated", "{args:?}");
    }
    let (exit, value) = env.wb(&["backend", "probe", "process"]);
    assert_eq!(
        (exit, &value["provider"]),
        (0, &json!("process")),
        "{value}"
    );
    let (exit, value) = env.wb(&["backend", "probe", "process", "--provider", BRIDGE]);
    assert_eq!(exit, 2, "{value}");
    assert_error(&value);
    assert_eq!(env.status()["selected"], Value::Null);
}

#[test]
fn starting_without_a_selection_uses_the_process_and_selects_nothing() {
    let env = Env::with_bridge("image");
    env.init_session();
    let value = env.start();
    assert_eq!(value["provider"], "process");
    assert_eq!(value["ready"], true);
    assert_eq!(value["selected"], Value::Null);
    assert_eq!(env.status()["selected"], Value::Null);
    assert_eq!(env.requests(), "");
}

#[test]
fn a_failed_start_keeps_the_selection_and_the_failure_and_never_uses_the_process() {
    for (mode, stamp, code, stage) in [
        ("refuse", 7, "BridgeFailed", "handshake"),
        ("service-only", 7, "ReadFailed", "read"),
        ("image", 8, "KnownBytesMismatch", "read"),
    ] {
        let env = Env::with_bridge(mode);
        env.init_session();
        env.use_image(stamp);
        env.select(BRIDGE);
        let attempts = env.start_fails(code);
        let attempts = attempts.as_array().unwrap();
        assert!(attempts.iter().all(|a| a["provider"] == BRIDGE), "{mode}");
        let last = attempts.last().unwrap();
        assert_eq!(last, &attempt(BRIDGE, stage, "failed"), "{mode}");

        let value = env.status();
        assert_eq!(value["selected"], BRIDGE);
        assert_eq!(&value["last_attempt"], last);
        assert_eq!(value["providers"][0]["status"], "unprobed");
        assert_eq!(value["providers"][1]["status"], "failed");
        assert_eq!(value["providers"][1]["failure"]["code"], code);

        // The marker is in this process, which a fallback could read.
        let (exit, value) = env.read(&marker(), "auto");
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
    }
}

#[test]
fn a_start_without_known_bytes_is_not_ready() {
    let env = Env::with_bridge("no-lists");
    env.init_session();
    env.use_image(7);
    env.select(BRIDGE);
    let attempts = env.start_fails("Unsupported");
    let last = attempts.as_array().unwrap().last().unwrap();
    assert_eq!(last, &attempt(BRIDGE, "handshake", "succeeded"));
    let value = env.status();
    assert_eq!(value["selected"], BRIDGE);
    assert_eq!(value["providers"][1]["status"], "unprobed");
}

#[test]
fn dma_is_reported_apart_from_the_local_providers() {
    let env = Env::new();
    env.init_session();
    env.change_session(|s| s.mode = Mode::Dma);
    let value = env.status();
    assert_eq!(value["dma"]["mode"], true, "{value}");
    assert_eq!(value["dma"]["root"], Value::Null, "{value}");
    assert_eq!(value["dma"]["status"], "unprobed", "{value}");
    // The session's pid is not one of this machine's, even when a process here has it.
    let (exit, value) = env.wb(&["backend", "probe", "--provider", "process"]);
    assert_eq!((exit, &value["code"]), (1, &json!("InvalidArgument")));
    assert_error(&value);
    assert_eq!(env.status()["last_attempt"], Value::Null);
    // It is not a provider that can be probed here.
    let (exit, value) = env.wb(&["backend", "probe", "--provider", "dma"]);
    assert_eq!(exit, 2, "{value}");
    assert_error(&value);
}

impl Env {
    fn snap(&self, tag: &str, more: &[&str]) -> (i32, Value) {
        let pid = pid();
        let mut args = vec!["mem", "snap", "--pid", &pid, "--tag", tag];
        args.extend(more);
        self.wb(&args)
    }

    /// Takes a snapshot and returns the report and the saved file.
    #[track_caller]
    fn snaps(&self, tag: &str, more: &[&str]) -> (Value, Value) {
        let (exit, report) = self.snap(tag, more);
        assert_eq!(exit, 0, "{report}");
        let text = std::fs::read_to_string(report["path"].as_str().unwrap()).unwrap();
        let saved: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(report["provider"], saved["provider"]);
        (report, saved)
    }

    /// Makes the bridge's messages too small to carry its `large` memory at once.
    fn limit_messages(&mut self) {
        let mut bridge: Value = serde_json::from_str(self.bridge.as_ref().unwrap()).unwrap();
        bridge["max_message_bytes"] = json!(4096);
        self.bridge = Some(bridge.to_string());
    }
}

/// The hex of the fake bridge's `large` memory in this range.
fn large(range: std::ops::Range<usize>) -> String {
    range.map(|i| format!("{:02x}", i % 251)).collect()
}

#[test]
fn a_snapshot_is_taken_through_the_selected_provider_and_records_it() {
    let env = Env::with_bridge("ok");
    env.select_bridge();
    let session = WorkbenchSession::load(&env.session_path())
        .unwrap()
        .unwrap();
    let started = session.process.unwrap().start_time.unwrap();
    for root in ["auto", "process"] {
        let (report, saved) = env.snaps("bridge", &["--root", root]);
        assert_eq!(saved["provider"], BRIDGE);
        assert_eq!(saved["process_start_time"], started);
        assert_eq!(saved["bytes"], 64);
        assert_eq!(saved["regions"][0]["base"], 0x1000);
        assert_eq!(report["skipped_bytes"], 0);
        assert!(report["warning"].is_null(), "{report}");
    }
}

#[test]
fn a_snapshot_without_a_selection_records_the_process() {
    let env = Env::with_bridge("ok");
    let (_, saved) = env.snaps("process", &["--max-total-bytes", "65536"]);
    assert_eq!(saved["provider"], "process");
    assert!(saved["process_start_time"].is_u64());
    assert_eq!(env.requests(), "");
}

#[test]
fn a_dma_snapshot_ignores_the_selection_and_records_dma() {
    let env = Env::with_bridge("ok");
    env.select_bridge();
    let (exit, value) = env.snap("dma", &["--root", "dma"]);
    assert_eq!((exit, &value["code"]), (1, &json!("DmaUnavailable")));
    assert_eq!(env.requests(), "");
}

#[test]
fn a_bridge_failure_fails_the_snapshot_without_using_the_process() {
    let fails = |env: &Env, code: &str| {
        let (exit, value) = env.snap("failed", &[]);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
        let (_, diff) = env.wb(&["mem", "diff", "--before", "failed", "--after", "failed"]);
        assert_eq!(diff["code"], "SnapshotReadFailed", "nothing is saved");
    };
    for (mode, code) in [
        ("refuse", "BridgeFailed"),
        ("no-lists", "Unsupported"),
        ("list-fails", "RegionsUnavailable"),
        ("exit-read", "BridgeClosed"),
    ] {
        let env = Env::with_bridge(mode);
        env.select_bridge();
        fails(&env, code);
    }
    let env = Env::new();
    env.select_bridge();
    fails(&env, "BridgeNotConfigured");
}

impl Env {
    /// Changes a saved snapshot file.
    fn change_snapshot(&self, tag: &str, change: impl FnOnce(&mut Value)) {
        let path = self.dir.path().join("snaps").join(format!("{tag}.json"));
        let mut saved = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        change(&mut saved);
        std::fs::write(&path, saved.to_string()).unwrap();
    }

    fn diff(&self, before: &str, after: &str) -> (i32, Value) {
        self.wb(&["mem", "diff", "--before", before, "--after", after])
    }

    #[track_caller]
    fn diff_fails(&self, before: &str, after: &str, code: &str) {
        let (exit, value) = self.diff(before, after);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
    }
}

#[test]
fn a_diff_compares_what_the_selected_provider_read() {
    let env = Env::with_bridge("ok");
    env.select_bridge();
    env.snaps("before", &[]);
    env.snaps("after", &[]);
    // The first four bytes the bridge serves are 00 01 02 03.
    env.change_snapshot("before", |s| {
        let bytes = s["regions"][0]["bytes"].as_str().unwrap();
        s["regions"][0]["bytes"] = json!(format!("ff{}", &bytes[2..]));
    });
    let requests = env.requests();
    let (exit, value) = env.diff("before", "after");
    assert_eq!(exit, 0, "{value}");
    let changes = value["result"]["changes"].as_array().unwrap();
    assert_eq!(changes[0]["address"], 0x1000, "{value}");
    assert_eq!(changes[0]["new"], 0x0302_0100, "{value}");
    // The files hold everything, so the target is not opened again.
    assert_eq!(env.requests(), requests);
}

#[test]
fn snapshots_from_different_providers_are_not_compared() {
    let env = Env::with_bridge("ok");
    env.select_bridge();
    env.snaps("bridge", &[]);
    env.select("process");
    env.snaps("process", &["--max-total-bytes", "65536"]);
    env.diff_fails("bridge", "process", "SnapshotProviderMismatch");
    env.diff_fails("process", "bridge", "SnapshotProviderMismatch");
    let (exit, value) = env.wb(&[
        "goal", "plan", "--goal", "health", "--before", "bridge", "--after", "process",
    ]);
    assert_eq!(exit, 1, "{value}");
    assert_eq!(value["code"], "SnapshotProviderMismatch", "{value}");
}

#[test]
fn a_snapshot_with_an_unknown_provider_keeps_the_other_identity_rules() {
    let env = Env::with_bridge("ok");
    env.select_bridge();
    env.snaps("new", &[]);
    env.snaps("old", &[]);
    env.change_snapshot("old", |s| {
        s.as_object_mut().unwrap().remove("provider").unwrap();
    });
    for (before, after) in [("old", "new"), ("new", "old"), ("old", "old")] {
        let (exit, value) = env.diff(before, after);
        assert_eq!(exit, 0, "{value}");
        assert_eq!(value["result"]["launch"], "verified", "{value}");
    }
    env.change_snapshot("old", |s| s["process_start_time"] = json!(1));
    env.diff_fails("old", "new", "SnapshotLaunchMismatch");
    env.change_snapshot("old", |s| s["pid"] = json!(1));
    env.diff_fails("old", "new", "SnapshotTargetMismatch");
}

#[test]
fn a_region_over_the_bridge_limit_is_read_in_parts() {
    let mut env = Env::with_bridge("large");
    env.limit_messages();
    env.select_bridge();
    let (report, saved) = env.snaps("large", &[]);
    assert_eq!(report["regions"], 1);
    assert_eq!(report["skipped_bytes"], 0);
    assert_eq!(saved["bytes"], 10_000);
    assert_eq!(saved["regions"][0]["bytes"], large(0..10_000));
    assert_eq!(env.requests().matches("read").count(), 6);
}

#[test]
fn a_part_that_cannot_be_read_is_reported_as_skipped() {
    let mut env = Env::with_bridge("large-gap");
    env.limit_messages();
    env.select_bridge();
    let (report, saved) = env.snaps("gap", &[]);
    // Each part is 1920 bytes, and the third holds the unreadable byte.
    assert_eq!(report["skipped_ranges"], 1);
    assert_eq!(report["skipped_bytes"], 1920);
    assert!(report["warning"].is_string(), "{report}");
    assert_eq!(
        saved["skipped"],
        json!([{"base": 0x1000 + 3840, "size": 1920}])
    );
    assert_eq!(saved["bytes"], 10_000 - 1920);
    assert_eq!(saved["regions"][0]["bytes"], large(0..3840));
    assert_eq!(saved["regions"][1]["base"], 0x1000 + 5760);
    assert_eq!(saved["regions"][1]["bytes"], large(5760..10_000));
}
#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(
        ex_style: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: *mut c_void,
        menu: *mut c_void,
        instance: *mut c_void,
        param: *mut c_void,
    ) -> *mut c_void;
    fn GetMessageW(message: *mut [u64; 8], window: *mut c_void, first: u32, last: u32) -> i32;
    fn DispatchMessageW(message: *const [u64; 8]) -> isize;
}

/// Shows a small window with `text` until this program ends, and returns its id. It never
/// takes the focus.
fn show_window(text: &'static str) -> String {
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const WS_POPUP_VISIBLE: u32 = 0x9000_0000;
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (class, title) = (wide("STATIC"), wide(text));
        let none = std::ptr::null_mut();
        // SAFETY: both strings end in a zero and outlive the call, and null is allowed for
        // everything else.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP_VISIBLE,
                0,
                0,
                200,
                60,
                none,
                none,
                none,
                none,
            )
        };
        send.send(window as usize).unwrap();
        // Larger than a MSG, and as aligned.
        let mut message = [0u64; 8];
        // SAFETY: `message` has room for a MSG, and only filled ones are dispatched.
        unsafe {
            while GetMessageW(&mut message, none, 0, 0) > 0 {
                DispatchMessageW(&message);
            }
        }
    });
    let window = receive.recv().unwrap();
    assert_ne!(window, 0, "no window: {}", std::io::Error::last_os_error());
    window.to_string()
}

#[test]
fn a_bridge_serves_the_whole_chain_and_is_not_replaced_once_it_breaks() {
    let mut env = Env::with_bridge("image");
    // A copy, so that it can be removed while the settings stay the same.
    let program = env.dir.path().join("bridge.exe");
    std::fs::copy(fake_bridge(), &program).unwrap();
    let mut bridge: Value = serde_json::from_str(env.bridge.as_ref().unwrap()).unwrap();
    bridge["executable"] = json!(program);
    env.bridge = Some(bridge.to_string());
    env.init_session();
    env.use_image(7);

    assert_eq!(env.probe(BRIDGE)["status"], "validated");
    assert_eq!(env.status()["selected"], Value::Null);
    assert_eq!(env.select(BRIDGE)["status"], "validated");
    assert_eq!(env.start()["ready"], true);

    for tag in ["before", "after"] {
        let (_, saved) = env.snaps(tag, &[]);
        assert_eq!(saved["provider"], BRIDGE);
        assert_eq!(saved["regions"][0]["base"], 0x1000);
    }
    // Each command starts the fake afresh, so its memory only differs if the file does.
    env.change_snapshot("before", |s| {
        let bytes = s["regions"][0]["bytes"].as_str().unwrap();
        assert!(bytes.starts_with("4d5a0000"), "{bytes}");
        s["regions"][0]["bytes"] = json!(format!("ff{}", &bytes[2..]));
    });
    let (exit, value) = env.diff("before", "after");
    assert_eq!(exit, 0, "{value}");
    let changes = value["result"]["changes"].as_array().unwrap();
    assert_eq!(changes[0]["address"], 0x1000, "{value}");
    assert_eq!(changes[0]["new"], 0x5A4D, "{value}");

    let window = show_window("Health 98");
    let verify = |more: &[&str]| {
        let args = ["verify", "number", "--window-id", &window];
        env.wb(&[&args, more].concat())
    };
    let (exit, value) = verify(&["--expect", "98", "--timeout", "20s"]);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["passed"], true, "{value}");
    // Only the revert of a failed check uses memory.
    let revert = |address: &str| {
        let revert = format!("write:{address}=7");
        verify(&["--expect", "100", "--timeout", "0s", "--revert", &revert])
    };
    assert!(!env.requests().contains("write"));
    let (exit, value) = revert("0x1000");
    assert_eq!(exit, 1, "{value}");
    assert_eq!(value["code"], "VerifyFailed", "{value}");
    assert_eq!(value["reverted"], true, "{value}");
    let requests = env.requests();
    let (_, after) = requests.split_once("write").expect(&requests);
    assert!(after.contains("read"), "{requests}");

    std::fs::remove_file(&program).unwrap();
    // Each of these would succeed through a handle to this process.
    let target = AtomicU32::new(5);
    let address = format!("0x{:x}", target.as_ptr() as usize);
    let attempts = json!([
        attempt(BRIDGE, "configure", "succeeded"),
        attempt(BRIDGE, "open", "failed"),
    ]);
    assert_eq!(env.fails("BridgeStartFailed"), attempts);
    for (exit, value) in [
        env.snap("broken", &["--max-total-bytes", "65536"]),
        revert(&address),
        env.wb(&["backend", "start"]),
    ] {
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], "BridgeStartFailed", "{value}");
        assert_eq!(value["attempts"], attempts, "{value}");
    }
    assert_eq!(target.load(Ordering::SeqCst), 5);
    env.diff_fails("before", "broken", "SnapshotReadFailed");
    assert_eq!(env.requests(), requests);
    let value = env.status();
    assert_eq!(value["selected"], BRIDGE);
    assert_eq!(value["providers"][0]["status"], "unprobed");
    assert_eq!(value["providers"][1]["status"], "failed");
}

#[test]
fn a_check_of_one_bridge_says_nothing_about_another() {
    let mut env = Env::with_bridge("image");
    env.init_session();
    env.use_image(7);
    env.select(BRIDGE);
    env.start();
    let used = env.bridge.clone();
    env.limit_messages();
    assert_eq!(env.status()["providers"][1]["status"], "unprobed");
    env.bridge = used;
    assert_eq!(env.status()["providers"][1]["status"], "validated");
}

impl Env {
    /// Binds the roles of the fake bridge's `scene` memory to the session's binary.
    fn bind_scene(&self) {
        let session = WorkbenchSession::load(&self.session_path())
            .unwrap()
            .unwrap();
        let mut db = BinaryDb::open(&self.dir.path().join("binary.db")).unwrap();
        for (name, offset) in [("position", 0x30), ("health", 0x50)] {
            db.record_fact(&FactWrite {
                binary_id: session.binary.as_ref().unwrap().sha256.clone(),
                kind: "field".into(),
                key: format!("Entity::{name}"),
                value: json!({"offset": offset, "ty": "f32"}),
                status: FactStatus::Observed,
                confidence: Confidence::Medium,
                source: Source::new("test", "1", Provenance::Derived),
                evidence: None,
                carried_from: None,
            })
            .unwrap();
        }
        drop(db);
        let places = json!([
            {"struct": "Camera", "field": "matrix", "address": "game.exe+0x140", "evidence": "a"},
            {"struct": "World", "field": "entities", "address": "game.exe+0x60", "evidence": "a"},
            {"struct": "World", "field": "local", "address": "game.exe+0x68", "evidence": "a"},
        ]);
        let mut roles = vec![
            json!({"role": "view_matrix", "kind": "binding", "key": "Camera::matrix", "ty": "f32[16]", "evidence": "a"}),
            json!({"role": "entity_list", "kind": "binding", "key": "World::entities", "ty": "ptr", "evidence": "a"}),
            json!({"role": "list_stride", "stride": 8, "evidence": "a"}),
            json!({"role": "local_player", "kind": "binding", "key": "World::local", "ty": "ptr", "evidence": "a"}),
            json!({"role": "feet", "kind": "field", "key": "Entity::position", "ty": "f32[3]", "evidence": "a"}),
            json!({"role": "health", "kind": "field", "key": "Entity::health", "min": 0, "max": 100, "evidence": "a"}),
        ];
        for role in ["head_position", "armor", "team", "name", "skeleton_root"] {
            roles.push(json!({"role": role, "absent": true, "evidence": "a"}));
        }
        let (exit, value) = self.wb(&["goal", "bind", "--batch", &places.to_string()]);
        assert_eq!(exit, 0, "{value}");
        let (exit, value) = self.wb(&["goal", "visual-bind", "--batch", &json!(roles).to_string()]);
        assert_eq!(exit, 0, "{value}");
        assert_eq!(value["visual"]["status"], "READY", "{value}");
    }

    fn check_scene(&self) -> (i32, Value) {
        self.wb(&["goal", "visual-check", "--width", "800", "--height", "400"])
    }
}

#[test]
fn a_scene_is_read_through_the_selected_bridge() {
    let env = Env::with_bridge("scene");
    env.init_session();
    env.use_image(7);
    env.select(BRIDGE);
    env.bind_scene();
    let (exit, value) = env.check_scene();
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["camera"]["role"], "view_matrix", "{value}");
    assert_eq!(value["camera"]["address"], 0x1140);
    let entities = value["entities"].as_array().unwrap();
    assert_eq!(entities.len(), 1, "{value}");
    assert_eq!(entities[0]["entity"], 0x1100);
    assert_eq!(entities[0]["world"]["address"], 0x1130);
    assert_eq!(entities[0]["world_screen"], json!({"x": 600.0, "y": 100.0}));
    assert_eq!(entities[0]["head"], Value::Null);
    assert_eq!(value["errors"].as_array().unwrap().len(), 1, "{value}");
    assert_eq!(value["errors"][0]["entity"], 0x9000);
    assert!(!env.requests().contains("write"));
}

#[test]
fn an_incomplete_recipe_does_not_open_the_target() {
    let env = Env::with_bridge("scene");
    env.select_bridge();
    let (exit, value) = env.check_scene();
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    assert_eq!(value["code"], "InvalidArgument", "{value}");
    assert_eq!(env.requests(), "");
}

#[test]
fn a_scene_never_falls_back_from_a_failed_bridge_to_the_process() {
    let env = Env::with_bridge("refuse");
    env.select_bridge();
    env.bind_scene();
    let (exit, value) = env.check_scene();
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    assert_eq!(value["code"], "BridgeFailed", "{value}");
    assert_eq!(
        value["attempts"],
        json!([
            attempt(BRIDGE, "configure", "succeeded"),
            attempt(BRIDGE, "open", "succeeded"),
            attempt(BRIDGE, "handshake", "failed"),
        ])
    );
}

impl Env {
    /// Checks the scene of a ready recipe, and expects the provider's own check to fail first.
    #[track_caller]
    fn scene_fails(&self, stamp: u8, code: &str) -> Value {
        self.init_session();
        self.use_image(stamp);
        self.select(BRIDGE);
        self.bind_scene();
        let (exit, value) = self.check_scene();
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
        assert!(value.get("camera").is_none(), "{value}");
        value["attempts"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .clone()
    }
}

#[test]
fn a_scene_check_validates_and_records_the_provider() {
    let env = Env::with_bridge("scene");
    env.init_session();
    env.use_image(7);
    env.select(BRIDGE);
    env.bind_scene();
    assert_eq!(env.status()["providers"][1]["status"], "unprobed");
    let (exit, value) = env.check_scene();
    assert_eq!(exit, 0, "{value}");
    let value = env.status();
    assert_eq!(value["selected"], BRIDGE);
    assert_eq!(value["providers"][1]["status"], "validated");
    assert_eq!(value["last_attempt"], attempt(BRIDGE, "read", "succeeded"));
}

impl Env {
    /// A session with a ready recipe for the fake bridge in a `scene` mode.
    fn with_scene(mode: &str) -> Self {
        let env = Self::with_bridge(mode);
        env.init_session();
        env.use_image(7);
        env.select(BRIDGE);
        env.bind_scene();
        env
    }

    fn check_frames(&self, frames: &str, interval_ms: &str) -> (i32, Value) {
        self.wb(&[
            "goal",
            "visual-check",
            "--width",
            "800",
            "--height",
            "400",
            "--frames",
            frames,
            "--interval-ms",
            interval_ms,
        ])
    }

    #[track_caller]
    fn frames_fail(&self, frames: &str, interval_ms: &str, code: &str) {
        let (exit, value) = self.check_frames(frames, interval_ms);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
        assert!(value.get("frames").is_none(), "{value}");
        assert!(value.get("camera").is_none(), "{value}");
    }
}

#[test]
fn frames_of_a_scene_must_show_a_change() {
    let env = Env::with_scene("scene");
    let (exit, mut value) = env.check_frames("3", "1");
    assert_eq!(exit, 1, "{value}");
    assert_eq!(value["code"], "FrameNotAdvancing", "{value}");
    assert_eq!(value["classification"], "StaleTransform", "{value}");
    assert_eq!(value["frame_count"], 3, "{value}");
    // The frames are as they were read, with the errors of their entities inside.
    let frames = value.as_object_mut().unwrap().remove("frames").unwrap();
    assert_failed_result(&value);
    assert_eq!(frames.as_array().unwrap().len(), 3);
    assert_stamps(frames.as_array().unwrap());
    let witness = &frames[2];
    assert_eq!(witness["entities"][0]["entity"], 0x1100, "{witness}");
    assert_eq!(witness["entities"][0]["world_status"], "on_screen");
    assert!(witness["entities"][0]["world"]["bytes"].is_array());
    assert_eq!(witness["entities"][0]["head_status"], Value::Null);
    assert_eq!(witness["errors"][0]["status"], "read_failed", "{witness}");

    let env = Env::with_scene("scene-healthy");
    let (exit, value) = env.check_frames("3", "1");
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["ok"], true, "{value}");
    assert!(value.get("code").is_none(), "{value}");
    assert_eq!(value["classification"], "NoFailure", "{value}");
    assert_eq!(value["frame_count"], 3, "{value}");
    let frames = value["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 3, "{value}");
    let screen = |at: usize| &frames[at]["entities"][0]["world_screen"];
    assert_eq!(screen(0), &json!({"x": 600.0, "y": 100.0}));
    assert_eq!(screen(1), &json!({"x": 400.0, "y": 100.0}));
    assert_stamps(frames);
    assert_eq!(unstamped(&frames[1]), unstamped(&frames[2]));
}

#[test]
fn frames_that_change_must_show_no_failure() {
    // How many entities could not be read in each frame.
    for (mode, classification, errors) in [
        ("scene-moves", "PooledEntity", [1, 1, 1]),
        ("scene-tears", "Tearing", [1, 0, 0]),
        ("scene-hidden", "NoProjectedTargets", [0, 0, 0]),
    ] {
        let env = Env::with_scene(mode);
        let (exit, mut value) = env.check_frames("3", "1");
        assert_eq!(exit, 1, "{mode}: {value}");
        assert_eq!(value["code"], "SceneValidationFailed", "{mode}: {value}");
        assert_eq!(value["classification"], classification, "{mode}: {value}");
        assert_eq!(value["frame_count"], 3, "{mode}: {value}");
        // The errors inside the frames have a shape of their own.
        let frames = value.as_object_mut().unwrap().remove("frames").unwrap();
        assert_failed_result(&value);
        let frames = frames.as_array().unwrap();
        assert_stamps(frames);
        let found: Vec<_> = frames
            .iter()
            .map(|frame| frame["errors"].as_array().unwrap().len())
            .collect();
        assert_eq!(found, errors, "{mode}");
        // The entity that can be read did move.
        let bytes = |at: usize| &frames[at]["entities"][0]["world"]["bytes"];
        assert!(bytes(0).is_array(), "{mode}");
        assert_ne!(bytes(0), bytes(1), "{mode}");

        // A stream prints the same frames, and does not judge them.
        let (exit, streamed, errors) = env.stream("3", "1");
        assert_eq!((exit, errors.as_str()), (0, ""), "{mode}");
        assert_stamps(&streamed);
        let plain = |frames: &[Value]| frames.iter().map(unstamped).collect::<Vec<_>>();
        assert_eq!(plain(&streamed), plain(frames), "{mode}");
    }
}

impl Env {
    /// Adds a visibility to the scene, whose generation never changes.
    fn bind_generation(&self, max_age_ms: u64) {
        let session = WorkbenchSession::load(&self.session_path())
            .unwrap()
            .unwrap();
        let mut db = BinaryDb::open(&self.dir.path().join("binary.db")).unwrap();
        for (name, offset, ty) in [("seen", 0x20, "u8"), ("seen_at", 0x24, "u32")] {
            db.record_fact(&FactWrite {
                binary_id: session.binary.as_ref().unwrap().sha256.clone(),
                kind: "field".into(),
                key: format!("Entity::{name}"),
                value: json!({"offset": offset, "ty": ty}),
                status: FactStatus::Observed,
                confidence: Confidence::Medium,
                source: Source::new("test", "1", Provenance::Derived),
                evidence: None,
                carried_from: None,
            })
            .unwrap();
        }
        drop(db);
        let roles = json!([
            {"role": "visibility", "kind": "field", "key": "Entity::seen", "evidence": "a"},
            {"role": "visibility_generation", "kind": "field", "key": "Entity::seen_at",
             "max_age_ms": max_age_ms, "evidence": "a"},
        ]);
        let (exit, value) = self.wb(&["goal", "visual-bind", "--batch", &roles.to_string()]);
        assert_eq!(exit, 0, "{value}");
        assert_eq!(value["visual"]["status"], "READY", "{value}");
    }
}

#[test]
fn a_stale_visibility_fails_a_check_but_not_a_stream() {
    // One scene moves, and the other is the same in every frame.
    for mode in ["scene-healthy", "scene"] {
        let env = Env::with_scene(mode);
        env.bind_generation(1);
        // The frames are at least 5 ms apart, so the generation is always too old.
        let (exit, mut value) = env.check_frames("3", "5");
        assert_eq!(exit, 1, "{mode}: {value}");
        assert_eq!(value["code"], "SceneValidationFailed", "{mode}: {value}");
        assert_eq!(value["classification"], "StaleVisibility", "{mode}");
        let frames = value.as_object_mut().unwrap().remove("frames").unwrap();
        assert_failed_result(&value);
        let generation = &frames[0]["entities"][0]["visibility_generation"];
        assert_eq!(generation["max_age_ms"], 1, "{mode}: {generation}");
        assert_eq!(generation["raw"]["address"], 0x1124, "{mode}: {generation}");

        let (exit, streamed, errors) = env.stream("3", "5");
        assert_eq!((exit, errors.as_str()), (0, ""), "{mode}");
        assert_eq!(streamed.len(), 3, "{mode}");

        let (exit, value) = env.check_scene();
        assert_eq!(exit, 0, "{mode}: {value}");
    }
}

/// The frame without when it was read.
fn unstamped(frame: &Value) -> Value {
    let mut frame = frame.clone();
    let fields = frame.as_object_mut().unwrap();
    assert!(fields.remove("sequence").unwrap().is_u64());
    assert!(fields.remove("timestamp_ms").unwrap().is_u64());
    frame
}

/// The frames of one check count up from 0, and their times never go back.
#[track_caller]
fn assert_stamps(frames: &[Value]) {
    for (at, frame) in frames.iter().enumerate() {
        assert_eq!(frame["sequence"], at, "{frame}");
    }
    let times = frames.iter().map(|frame| frame["timestamp_ms"].as_u64());
    assert!(times.is_sorted());
}

#[test]
fn one_frame_of_a_scene_is_printed_alone() {
    let env = Env::with_scene("scene");
    let (exit, value) = env.check_scene();
    assert_eq!(exit, 0, "{value}");
    let mut keys: Vec<_> = value.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        ["camera", "entities", "errors", "sequence", "timestamp_ms"]
    );
    assert_eq!(value["sequence"], 0);
    let (exit, again) = env.check_frames("1", "0");
    assert_eq!(exit, 0, "{again}");
    assert_eq!(unstamped(&again), unstamped(&value));
}

#[test]
fn frames_and_their_interval_have_bounds() {
    let env = Env::with_scene("scene-healthy");
    for (frames, interval_ms) in [("0", "16"), ("121", "16"), ("1", "1001"), ("2", "1001")] {
        env.frames_fail(frames, interval_ms, "InvalidArgument");
    }
    assert_eq!(env.requests(), "");
    for (frames, interval_ms, count) in [("120", "0", 120), ("2", "1000", 2)] {
        let (exit, value) = env.check_frames(frames, interval_ms);
        assert_eq!(exit, 0, "{value}");
        assert_eq!(value["frame_count"], count);
    }
}

#[test]
fn a_bridge_that_fails_between_frames_is_not_replaced() {
    let env = Env::with_scene("scene-ends");
    // The first frame alone can be read.
    let (exit, value) = env.check_scene();
    assert_eq!(exit, 0, "{value}");
    env.frames_fail("3", "1", "ReadFailed");
    let value = env.status();
    assert_eq!(value["selected"], BRIDGE);
    assert_eq!(value["providers"][0]["status"], "unprobed");
}

impl Env {
    fn stream_command(&self, frames: &str, interval_ms: &str) -> Command {
        self.command(&[
            "goal",
            "visual-check",
            "--width",
            "800",
            "--height",
            "400",
            "--frames",
            frames,
            "--interval-ms",
            interval_ms,
            "--stream",
        ])
    }

    /// The exit code of a whole stream, its frames, and its stderr.
    fn stream(&self, frames: &str, interval_ms: &str) -> (i32, Vec<Value>, String) {
        let out = self.stream_command(frames, interval_ms).output().unwrap();
        let lines = String::from_utf8(out.stdout).unwrap();
        let frames = lines.lines().map(frame).collect();
        let errors = String::from_utf8(out.stderr).unwrap();
        (out.status.code().unwrap(), frames, errors)
    }

    /// Expects a stream to end with `code` on stderr, and returns the frames before it.
    #[track_caller]
    fn stream_fails(&self, frames: &str, interval_ms: &str, code: &str) -> Vec<Value> {
        let (exit, frames, errors) = self.stream(frames, interval_ms);
        assert_eq!(exit, 1, "{errors}");
        let value: Value = serde_json::from_str(&errors).unwrap();
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
        frames
    }
}

/// Parses one line of a stream, which must be a whole frame.
#[track_caller]
fn frame(line: &str) -> Value {
    let value: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}"));
    assert!(value["camera"].is_object(), "{value}");
    assert!(value["entities"].is_array(), "{value}");
    value
}

#[test]
fn a_stream_prints_each_frame_when_it_is_read() {
    let env = Env::with_scene("scene-moves");
    // All the frames take two minutes, so these lines cannot come from a finished command.
    let mut child = env
        .stream_command("120", "1000")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next = || frame(&lines.next().unwrap().unwrap());
    let (first, second) = (next(), next());
    let running = child.try_wait().unwrap().is_none();
    child.kill().unwrap();
    child.wait().unwrap();
    // The bridge holds this lock until it ends too.
    let requests = std::fs::File::open(env.requests_path()).unwrap();
    requests.lock().unwrap();
    assert!(running);
    let screen = |frame: &Value| frame["entities"][0]["world_screen"].clone();
    assert_eq!(screen(&first), json!({"x": 600.0, "y": 100.0}));
    assert_eq!(screen(&second), json!({"x": 400.0, "y": 100.0}));
}

#[test]
fn a_stream_has_the_frames_of_the_whole_result_and_nothing_else() {
    let env = Env::with_scene("scene-moves");
    let (exit, frames, errors) = env.stream("3", "1");
    assert_eq!((exit, errors.as_str()), (0, ""));
    let (_, whole) = env.check_frames("3", "1");
    assert_stamps(&frames);
    let whole = whole["frames"].as_array().unwrap();
    let plain = |frames: &[Value]| frames.iter().map(unstamped).collect::<Vec<_>>();
    assert_eq!(plain(&frames), plain(whole));
}

#[test]
fn a_stream_without_a_change_prints_all_its_frames() {
    let env = Env::with_scene("scene");
    let (exit, frames, errors) = env.stream("3", "1");
    assert_eq!((exit, errors.as_str()), (0, ""));
    assert_eq!(frames.len(), 3);
    assert_stamps(&frames);
    let first = unstamped(&frames[0]);
    assert!(frames.iter().all(|frame| unstamped(frame) == first));
}

#[test]
fn a_stream_keeps_its_frames_when_the_bridge_fails_and_is_not_replaced() {
    let env = Env::with_scene("scene-ends");
    assert_eq!(env.stream_fails("3", "1", "ReadFailed").len(), 1);
    let value = env.status();
    assert_eq!(value["selected"], BRIDGE);
    assert_eq!(value["providers"][0]["status"], "unprobed");
}

#[test]
fn a_stream_is_refused_before_the_target_is_opened() {
    let env = Env::with_scene("scene-moves");
    for (frames, interval_ms) in [("0", "1"), ("1", "1"), ("2", "1001")] {
        let printed = env.stream_fails(frames, interval_ms, "InvalidArgument");
        assert!(printed.is_empty());
    }
    assert_eq!(env.requests(), "");
}

#[test]
fn a_stream_checks_the_provider_first() {
    let env = Env::with_bridge("scene");
    env.init_session();
    env.use_image(8);
    env.select(BRIDGE);
    env.bind_scene();
    let printed = env.stream_fails("2", "1", "KnownBytesMismatch");
    assert!(printed.is_empty());
}

#[test]
fn a_scene_is_not_read_when_the_known_bytes_differ() {
    let env = Env::with_bridge("scene");
    let last = env.scene_fails(8, "KnownBytesMismatch");
    assert_eq!(last, attempt(BRIDGE, "read", "failed"));
    // Only the known bytes were read.
    assert_eq!(env.requests().matches("read").count(), 1);
    assert_eq!(env.status()["providers"][1]["status"], "failed");
}

#[test]
fn a_scene_is_not_read_without_known_bytes() {
    let env = Env::with_bridge("no-lists");
    let last = env.scene_fails(7, "Unsupported");
    assert_eq!(last, attempt(BRIDGE, "handshake", "succeeded"));
    assert!(!env.requests().contains("read"));
    assert_eq!(env.status()["providers"][1]["status"], "unprobed");
}

impl Env {
    /// A DMA session with a ready recipe. The bridge is selected and would serve the scene, so
    /// using it instead of DMA would succeed and leave requests.
    fn with_dma_scene() -> Self {
        let env = Self::with_scene("scene");
        env.change_session(|s| s.mode = Mode::Dma);
        env
    }

    /// Writes a stand-in for a MemProcFS mount with the memory of the fake bridge's `scene`
    /// mode, and `stamp` in its PE header as in `use_image`. It has only the process `pid`.
    fn dma_mount(&self, pid: &str, stamp: u8) -> PathBuf {
        const BASE: usize = 0x1000;
        let mut memory = vec![0; BASE + 0x200];
        let mut put = |at: usize, bytes: &[u8]| {
            memory[BASE + at..BASE + at + bytes.len()].copy_from_slice(bytes);
        };
        put(0, b"MZ");
        put(60, &[64]);
        put(64, b"PE\0\0");
        put(68, &[stamp; 20]);
        put(0x60, &0x1080u64.to_le_bytes());
        put(0x80, &0x1100u64.to_le_bytes());
        put(0x88, &0x9000u64.to_le_bytes());
        for (at, value) in [(0x130, 1f32), (0x134, 1.0), (0x138, 2.0)] {
            put(at, &value.to_le_bytes());
        }
        for element in [0, 5, 10, 14] {
            put(0x140 + element * 4, &1f32.to_le_bytes());
        }
        let mount = self.dir.path().join("mount");
        let process = mount.join("pid").join(pid);
        std::fs::create_dir_all(&process).unwrap();
        std::fs::write(process.join("memory.pmem"), memory).unwrap();
        std::fs::write(process.join("maps.txt"), "0x1000 0x200 rw image\n").unwrap();
        std::fs::write(
            process.join("modules.txt"),
            "game.exe 0x1000 0x200 C:\\game\\game.exe\n",
        )
        .unwrap();
        mount
    }

    fn check_dma_scene(&self, mount: Option<&Path>) -> (i32, Value) {
        let mut command =
            self.command(&["goal", "visual-check", "--width", "800", "--height", "400"]);
        if let Some(mount) = mount {
            command.env("MAKINGREST_DMA_ROOT", mount);
        }
        let out = command.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"));
        (out.status.code().unwrap(), value)
    }

    /// Expects the DMA root to fail its check because of `cause`, with no scene and no use of a
    /// local provider.
    #[track_caller]
    fn dma_scene_fails(&self, mount: Option<&Path>, cause: &str) {
        let (exit, value) = self.check_dma_scene(mount);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], "ProviderUnvalidated", "{value}");
        assert!(
            value["message"].as_str().unwrap().contains(cause),
            "{value}"
        );
        assert!(value.get("camera").is_none(), "{value}");
        assert!(value.get("attempts").is_none(), "{value}");
        self.no_local_provider_was_used();
    }

    #[track_caller]
    fn no_local_provider_was_used(&self) {
        assert_eq!(self.requests(), "");
        let value = self.status();
        assert_eq!(value["last_attempt"], Value::Null, "{value}");
        for provider in value["providers"].as_array().unwrap() {
            assert_eq!(provider["status"], "unprobed", "{value}");
        }
    }
}

#[test]
fn a_scene_of_a_dma_session_is_read_through_dma() {
    let env = Env::with_dma_scene();
    let mount = env.dma_mount(&pid(), 7);
    let (exit, value) = env.check_dma_scene(Some(&mount));
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["camera"]["address"], 0x1140, "{value}");
    let entities = value["entities"].as_array().unwrap();
    assert_eq!(entities.len(), 1, "{value}");
    assert_eq!(entities[0]["entity"], 0x1100);
    assert_eq!(entities[0]["world_screen"], json!({"x": 600.0, "y": 100.0}));
    assert_eq!(value["errors"][0]["entity"], 0x9000, "{value}");
    env.no_local_provider_was_used();
}

#[test]
fn a_scene_is_not_read_through_dma_when_the_known_bytes_differ() {
    let env = Env::with_dma_scene();
    // The rest of the scene is there, so only the check of the known bytes can stop it.
    let mount = env.dma_mount(&pid(), 8);
    env.dma_scene_fails(Some(&mount), "KnownBytesMismatch");
}

/// The first joint of [`Env::candidate_mount`], and the one below it.
const JOINT: u64 = 0x2_0000;
const CHILD: u64 = JOINT + 0x80;

impl Env {
    /// The memory of [`Self::dma_mount`] with a native hierarchy of two joints.
    fn candidate_mount(&self) -> PathBuf {
        let mount = self.dma_mount(&pid(), 7);
        let process = mount.join("pid").join(pid());
        let file = process.join("memory.pmem");
        let mut memory = std::fs::read(&file).unwrap();
        memory.resize(JOINT as usize + 0x1000, 0);
        let mut put = |at: u64, bytes: &[u8]| {
            memory[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
        };
        let [hierarchy, transforms, parents, pointers] =
            [0x200, 0x300, 0x400, 0x500].map(|at| JOINT + at);
        put(hierarchy + 0x10, &4i32.to_le_bytes());
        put(hierarchy + 0x28, &(hierarchy + 0x38).to_le_bytes());
        put(hierarchy + 0x38, &2i32.to_le_bytes());
        put(hierarchy + 0x18, &transforms.to_le_bytes());
        put(hierarchy + 0x20, &parents.to_le_bytes());
        put(hierarchy + 0x30, &pointers.to_le_bytes());
        for (index, joint) in [(0u32, JOINT), (1, CHILD)] {
            let at = u64::from(index);
            put(joint + 0x28, &hierarchy.to_le_bytes());
            put(joint + 0x30, &index.to_le_bytes());
            put(pointers + at * 8, &joint.to_le_bytes());
            put(parents + at * 4, &(index as i32 - 1).to_le_bytes());
            // A position, then a rotation and a scale of nothing.
            for (offset, value) in [(0, 1f32), (8, 2.0), (28, 1.0), (32, 1.0), (36, 1.0)] {
                put(transforms + at * 48 + offset, &value.to_le_bytes());
            }
            put(transforms + at * 48 + 24, &1f32.to_le_bytes());
        }
        // The first joint is at (1, 1, 2), as the entity of the scene.
        put(transforms + 4, &1f32.to_le_bytes());
        std::fs::write(file, memory).unwrap();
        std::fs::write(
            process.join("maps.txt"),
            "0x1000 0x200 rw image\n0x20000 0x1000 rw private\n",
        )
        .unwrap();
        mount
    }

    /// The exit code, stdout and stderr of `goal visual-candidates` for `JOINT`.
    fn candidates(&self, mount: &Path, more: &[&str]) -> (i32, String, String) {
        let mut args = vec!["goal", "visual-candidates", "--addr", "0x20000"];
        args.extend(["--width", "800", "--height", "400"]);
        args.extend(more);
        let out = self
            .command(&args)
            .env("MAKINGREST_DMA_ROOT", mount)
            .output()
            .unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    }
}

#[test]
fn candidates_are_projected_with_the_camera_of_the_recipe() {
    let env = Env::with_dma_scene();
    let mount = env.candidate_mount();
    let links = json!([[JOINT, CHILD]]);
    let text = links.to_string();
    let more = ["--entity", "0x30000", "--links", &text];
    let (exit, out, errors) = env.candidates(&mount, &more);
    assert_eq!((exit, errors.as_str()), (0, ""), "{out}");
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["sequence"], 0, "{value}");
    assert_eq!(value["entity"], 0x30000, "{value}");
    assert_eq!(value["hierarchy"], JOINT + 0x200, "{value}");
    assert_eq!(value["camera"]["address"], 0x1140, "{value}");
    assert_eq!(value["links"], links, "{value}");
    let joints = value["joints"].as_array().unwrap();
    assert_eq!(joints.len(), 2, "{value}");
    assert_eq!(
        (&joints[0]["id"], &joints[0]["parent"]),
        (&json!(JOINT), &Value::Null)
    );
    assert_eq!(
        (&joints[1]["id"], &joints[1]["parent"]),
        (&json!(CHILD), &json!(JOINT))
    );
    assert_eq!(joints[0]["world"], json!([1.0, 1.0, 2.0]), "{value}");
    assert_eq!(
        joints[0]["screen"],
        json!({"x": 600.0, "y": 100.0}),
        "{value}"
    );
    assert_eq!(joints[0]["status"], "on_screen", "{value}");

    let (exit, out, _) = env.candidates(&mount, &["--frames", "2", "--interval-ms", "1"]);
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        (exit, &value["ok"], &value["frame_count"]),
        (0, &json!(true), &json!(2))
    );
    assert_stamps(value["frames"].as_array().unwrap());
    env.no_local_provider_was_used();
}

#[test]
fn a_stream_of_candidates_has_one_frame_on_each_line() {
    let env = Env::with_dma_scene();
    let mount = env.candidate_mount();
    let stream = ["--stream", "--frames", "3", "--interval-ms", "1"];
    let (exit, out, errors) = env.candidates(&mount, &stream);
    assert_eq!((exit, errors.as_str()), (0, ""), "{out}");
    let frames: Vec<Value> = out
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 3);
    assert_stamps(&frames);
    for frame in &frames {
        assert_eq!(frame["joints"].as_array().unwrap().len(), 2, "{frame}");
        assert!(frame.get("entities").is_none(), "{frame}");
    }

    // An unknown joint, a joint joined to itself, and a stream of one frame.
    let unknown = format!("[[{JOINT}, 1]]");
    let itself = format!("[[{JOINT}, {JOINT}]]");
    for more in [
        ["--stream", "--frames", "3", "--links", &unknown],
        ["--stream", "--frames", "3", "--links", &itself],
        ["--stream", "--frames", "1", "--links", "[]"],
    ] {
        let (exit, out, errors) = env.candidates(&mount, &more);
        assert_eq!((exit, out.as_str()), (1, ""), "{errors}");
        let value: Value = serde_json::from_str(&errors).unwrap();
        assert_error(&value);
        assert_eq!(value["code"], "InvalidArgument", "{value}");
    }
    env.no_local_provider_was_used();
}

/// A pid of the DMA target that no local process has.
const REMOTE_PID: u32 = 0xdead_beef;

#[test]
fn a_dma_scene_needs_no_local_process_with_the_saved_pid() {
    let env = Env::with_dma_scene();
    env.change_session(|s| s.process.as_mut().unwrap().pid = REMOTE_PID);
    let mount = env.dma_mount(&REMOTE_PID.to_string(), 7);
    let (exit, value) = env.check_dma_scene(Some(&mount));
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["camera"]["address"], 0x1140, "{value}");
    assert_eq!(value["entities"][0]["entity"], 0x1100, "{value}");
    env.no_local_provider_was_used();

    // The known bytes are still checked.
    let mount = env.dma_mount(&REMOTE_PID.to_string(), 8);
    env.dma_scene_fails(Some(&mount), "KnownBytesMismatch");
}

#[test]
fn a_dma_scene_without_a_session_process_is_refused() {
    let env = Env::with_dma_scene();
    env.change_session(|s| s.process = None);
    let mount = env.dma_mount(&pid(), 7);
    let (exit, value) = env.check_dma_scene(Some(&mount));
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    assert_eq!(value["code"], "SessionNoProcess", "{value}");
    assert_eq!(env.requests(), "");
}

#[test]
fn a_dma_scene_without_a_mount_never_falls_back_to_a_local_provider() {
    let env = Env::with_dma_scene();
    env.dma_scene_fails(None, "DmaUnavailable");
    let missing = env.dir.path().join("missing");
    env.dma_scene_fails(Some(&missing), "MountUnavailable");
}

impl Env {
    /// A DMA session on `REMOTE_PID` with a mount that has it. The selected bridge would serve
    /// the reads, so using it would succeed and leave requests.
    fn with_dma_target() -> (Self, PathBuf) {
        let env = Self::with_dma_scene();
        env.change_session(|s| s.process.as_mut().unwrap().pid = REMOTE_PID);
        let session = WorkbenchSession::load(&env.session_path())
            .unwrap()
            .unwrap();
        let mut db = BinaryDb::open(&env.dir.path().join("binary.db")).unwrap();
        db.record_fact(&FactWrite {
            binary_id: session.binary.unwrap().sha256,
            kind: "signature".into(),
            key: "scene".into(),
            value: json!({
                "bytes": "8010000000000000",
                "mask": "ffffffffffffffff",
                "module_hint": "game.exe",
            }),
            status: FactStatus::Observed,
            confidence: Confidence::Medium,
            source: Source::new("test", "1", Provenance::Derived),
            evidence: None,
            carried_from: None,
        })
        .unwrap();
        drop(db);
        let mount = env.dma_mount(&REMOTE_PID.to_string(), 7);
        (env, mount)
    }

    fn wb_dma(&self, mount: &Path, args: &[&str]) -> (i32, Value) {
        let mut command = self.command(args);
        let out = command.env("MAKINGREST_DMA_ROOT", mount).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{args:?}: {e}: {text}"));
        (out.status.code().unwrap(), value)
    }

    #[track_caller]
    fn dma_ok(&self, mount: &Path, args: &[&str]) -> Value {
        let (exit, value) = self.wb_dma(mount, args);
        assert_eq!(exit, 0, "{args:?}: {value}");
        value
    }

    #[track_caller]
    fn dma_fails(&self, mount: &Path, args: &[&str], code: &str) {
        let (exit, value) = self.wb_dma(mount, args);
        assert_eq!(exit, 1, "{args:?}: {value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{args:?}: {value}");
    }
}

/// Commands that open the session's process, with what to look for in their report.
const DMA_COMMANDS: [(&[&str], &str, &str); 8] = [
    (
        &[
            "mem",
            "read",
            "--session",
            "--addr",
            "0x1130",
            "--type",
            "f32",
        ],
        "/value",
        "1.0",
    ),
    (
        &[
            "mem",
            "write",
            "--session",
            "--addr",
            "0x11f0",
            "--type",
            "u32",
            "--value",
            "7",
        ],
        "/ok",
        "true",
    ),
    (
        &["mem", "modules", "--session"],
        "/modules/0/name",
        "\"game.exe\"",
    ),
    (
        &["mem", "snap", "--session", "--tag", "dma"],
        "/provider",
        "\"dma\"",
    ),
    (
        &[
            "static",
            "sig",
            "find",
            "--session",
            "--module",
            "game.exe",
            "--pattern",
            "80 10 00 00 00 00 00 00",
        ],
        "/rva",
        "\"0x60\"",
    ),
    (
        &[
            "static",
            "sig",
            "find",
            "--session",
            "--batch",
            r#"["scene"]"#,
        ],
        "/found",
        "1",
    ),
    (&["backend", "probe"], "/status", "\"validated\""),
    (&["backend", "start"], "/ready", "true"),
];

#[test]
fn commands_on_a_dma_session_read_its_process_through_dma() {
    let (env, mount) = Env::with_dma_target();
    for (args, field, expected) in DMA_COMMANDS {
        let value = env.dma_ok(&mount, args);
        let found = value.pointer(field).map(Value::to_string);
        assert_eq!(found.as_deref(), Some(expected), "{args:?}: {value}");
    }
    env.no_local_provider_was_used();
}

#[test]
fn a_memory_batch_on_a_dma_session_reads_through_dma() {
    let (env, mount) = Env::with_dma_target();
    let file = env.dir.path().join("ops.json");
    let file = file.to_str().unwrap();
    let args = ["mem", "batch", "--session", "--batch-file", file];
    let ops = json!([
        {"op": "read", "addr": "0x1130", "type": "f32"},
        {"op": "read", "addr": "0x900000"},
        {"op": "ptr", "base": "0x1060", "offsets": ["0x0"], "type": "u64"},
        {"op": "struct", "addr": "0x1130", "layout": "x=0:f32,z=8:f32"},
        {"op": "modules"},
        {"op": "regions"},
    ]);
    // Windows PowerShell starts its UTF-8 files with a byte order mark.
    std::fs::write(file, format!("\u{feff}{ops}")).unwrap();
    let value = env.dma_ok(&mount, &args);
    assert_eq!(value["pid"], REMOTE_PID, "{value}");
    assert_eq!(value["root"]["kind"], "dma", "{value}");
    assert_eq!(value["succeeded"], 5, "{value}");
    assert_eq!(value["failed"], 1, "{value}");
    let results = &value["results"];
    assert_eq!(results[0]["value"]["value"], 1.0, "{value}");
    assert_eq!(results[1]["ok"], false, "{value}");
    assert_eq!(results[2]["value"]["value"], 0x1100, "{value}");
    assert_eq!(results[3]["value"]["fields"][1]["value"], 2.0, "{value}");
    assert_eq!(results[4]["value"]["modules"][0]["name"], "game.exe");
    assert_eq!(results[5]["value"]["count"], 1, "{value}");

    // References read through DMA what the same numbers written out do.
    let layout = "x=0x30:f32,z=0x38:f32";
    let linked = json!([
        {"id": "p", "op": "ptr", "base": "0x1060", "offsets": ["0x0"], "type": "ptr"},
        {"op": "struct", "addr": "$p.value", "layout": layout},
        {"op": "struct", "addr": "0x1100", "layout": layout},
        {"id": "path", "op": "ptr", "base": "0x1060", "offsets": ["0x0", "0x30"], "type": "f32"},
        {"op": "read", "addr": {"from": "path", "path": "address"}, "type": "f32"},
        {"id": "gone", "op": "read", "addr": "0x900000"},
        {"op": "read", "addr": "$gone.value"},
    ]);
    std::fs::write(file, linked.to_string()).unwrap();
    let value = env.dma_ok(&mount, &args);
    assert_eq!(value["succeeded"], 5, "{value}");
    let results = &value["results"];
    assert_eq!(results[1]["value"], results[2]["value"], "{value}");
    assert_eq!(results[1]["value"]["fields"][1]["value"], 2.0, "{value}");
    assert_eq!(results[1]["references"][0]["resolved"], "0x1100", "{value}");
    assert_eq!(results[4]["value"]["value"], 1.0, "{value}");
    assert_eq!(results[6]["code"], "BadReference", "{value}");

    std::fs::write(file, r#"[{"op": "read", "addr": "0x900000"}]"#).unwrap();
    let (exit, value) = env.wb_dma(&mount, &args);
    assert_eq!(exit, 1, "{value}");
    assert_eq!(value["code"], "BatchReadFailed", "{value}");
    assert_eq!(value["results"][0]["ok"], false, "{value}");
    env.no_local_provider_was_used();
}

/// A comparison without what depends on the target it was taken from: where its bases are, and
/// when it ran.
fn comparison_evidence(report: &Value) -> Value {
    let mut report = report.clone();
    for name in ["pid", "root", "source", "timing"] {
        assert!(report.as_object_mut().unwrap().remove(name).is_some());
    }
    for base in report["bases"].as_array_mut().unwrap() {
        base.as_object_mut().unwrap().remove("base");
        // Each root words the cause, and DMA has a code of its own for a failed read.
        if let Some(code) = base["code"].as_str() {
            let code = code.strip_prefix("Dma").unwrap_or(code);
            *base = json!({"index": base["index"], "ok": base["ok"], "code": code});
        }
    }
    report
}

#[test]
fn a_comparison_finds_the_same_in_a_process_and_through_dma() {
    const POINTER: u64 = 0x1234_5678;
    const UNREADABLE: &str = "0x800000000000";
    let (env, mount) = Env::with_dma_target();
    let file = mount
        .join("pid")
        .join(REMOTE_PID.to_string())
        .join("memory.pmem");
    // Two objects of 32 bytes: the same value, a pointer, a number of its own, and a zero. The
    // zero of the second is a counter.
    let words: [u64; 8] = [7, POINTER, 1, 0, 7, POINTER + 8, 2, 1];
    let local = words.map(AtomicU64::new);
    let mut memory = std::fs::read(&file).unwrap();
    for (at, word) in words.iter().enumerate() {
        memory[0x1000 + at * 8..][..8].copy_from_slice(&word.to_le_bytes());
    }
    std::fs::write(&file, memory).unwrap();

    let moved = local.as_ptr() as u64;
    let stop = AtomicBool::new(false);
    let (dma, process) = std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut file = std::fs::File::options().write(true).open(&file).unwrap();
            for count in 2u64.. {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                local[7].store(count, Ordering::Relaxed);
                file.seek(SeekFrom::Start(0x1038)).unwrap();
                file.write_all(&count.to_le_bytes()).unwrap();
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let run = |env: &Env, at: u64, target: &[&str]| {
            let [a, b] = [at, at + 32].map(|base| format!("0x{base:x}"));
            let args = [
                &["mem", "compare", "--base", &a, "--base", &b][..],
                &["--base", UNREADABLE, "--base", "gone.dll+0x10"],
                &["--len", "32", "--interval-ms", "60"],
                target,
            ]
            .concat();
            env.wb_dma(&mount, &args)
        };
        let results = (
            run(&env, 0x1000, &["--session"]),
            run(&Env::new(), moved, &["--pid", &pid(), "--root", "process"]),
        );
        stop.store(true, Ordering::Relaxed);
        results
    });
    std::hint::black_box(&local);
    assert_eq!((dma.0, process.0), (0, 0), "{dma:?} {process:?}");
    let (dma, process) = (dma.1, process.1);
    assert_eq!(dma["root"]["kind"], "dma", "{dma}");
    assert_eq!(process["root"]["kind"], "process", "{process}");
    assert_eq!(comparison_evidence(&dma), comparison_evidence(&process));
    assert_eq!(
        dma["rows"],
        json!([
            {"offset": "0x0", "size": 8, "across": "same", "stable": "0-1", "unreadable": "2-3"},
            {"offset": "0x8", "size": 8, "across": "different", "stable": "0-1", "pointer_like": "0-1", "unreadable": "2-3"},
            {"offset": "0x10", "size": 8, "across": "different", "stable": "0-1", "unreadable": "2-3"},
            {"offset": "0x18", "size": 8, "across": "different", "stable": "0", "changed": "1", "unreadable": "2-3"},
        ]),
        "{dma}"
    );
    assert_eq!((&dma["read"], &dma["failed"]), (&json!(2), &json!(2)));
    assert_eq!(dma["bases"][2]["code"], "DmaReadFailed", "{dma}");
    assert_eq!(dma["bases"][3]["code"], "ModuleNotFound", "{dma}");
    assert!(dma["caveats"]["tearing"].is_string(), "{dma}");
    assert!(dma["caveats"]["paused_input"].is_string(), "{dma}");
    assert_only_envelopes(&dma);
    env.no_local_provider_was_used();
}

#[test]
fn a_comparison_reads_each_sample_in_one_bridge_request() {
    let env = Env::with_bridge("ok");
    env.select_bridge();
    let pid = pid();
    let compare = |more: &[&str]| {
        let args = [
            &["mem", "compare", "--pid", &pid, "--interval-ms", "0"],
            more,
        ]
        .concat();
        env.wb(&args)
    };
    let (exit, value) = compare(&["--base", "0x1000", "0x1010", "0x1020", "--len", "16"]);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["rows"][0]["across"], "different", "{value}");
    assert_eq!(value["rows"][0]["stable"], "0-2", "{value}");
    assert!(value["warning"].as_str().unwrap().contains("paused"));
    let requests = env.requests();
    let count = |op: &str| requests.lines().filter(|line| *line == op).count();
    assert_eq!((count("read_batch"), count("read")), (3, 0), "{requests}");
    assert_eq!(count("hello"), 1, "{requests}");

    // An address that cannot be read leaves the bridge running for the others.
    let (exit, value) = compare(&["--base", "0x1000", "0x9000", "--len", "16"]);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["bases"][0]["stable"], 2, "{value}");
    assert_eq!(value["bases"][1]["code"], "ReadFailed", "{value}");

    let (exit, value) = compare(&["--base", "0x9000", "0xa000", "--len", "16"]);
    assert_eq!(exit, 1, "{value}");
    assert_failed_result(&value);
    assert_eq!(value["code"], "BatchReadFailed", "{value}");
    assert_eq!(value["bases"][1]["code"], "ReadFailed", "{value}");
}

#[test]
fn a_tape_replays_what_a_comparison_finds_in_a_process_and_through_dma() {
    let (env, mount) = Env::with_dma_target();
    let file = mount
        .join("pid")
        .join(REMOTE_PID.to_string())
        .join("memory.pmem");
    let words: [u64; 8] = [7, 0x1234_5678, 1, 0, 7, 0x1234_5680, 2, 0];
    let mut memory = std::fs::read(&file).unwrap();
    for (at, word) in words.iter().enumerate() {
        memory[0x1000 + at * 8..][..8].copy_from_slice(&word.to_le_bytes());
    }
    std::fs::write(&file, memory).unwrap();
    let local = Env::new();
    let (at, pid) = (words.as_ptr() as u64, pid());

    let run = |env: &Env, at: u64, target: &[&str]| {
        let [a, b] = [at, at + 32].map(|base| format!("0x{base:x}"));
        let what = [
            &["--base", &a, &b, "0x800000000000", "gone.dll+0x10"][..],
            &["--len", "32", "--interval-ms", "1"],
            target,
        ]
        .concat();
        let live = env.dma_ok(&mount, &[&["mem", "compare"], &what[..]].concat());
        let taped = env.dma_ok(&mount, &[&["mem", "tape", "record"], &what[..]].concat());
        assert_eq!((&taped["read"], &taped["failed"]), (&json!(2), &json!(2)));
        let id = taped["tape"].as_str().unwrap().to_string();
        assert!(env.dir.path().join(format!("tapes/{id}.json")).is_file());
        (live, id)
    };
    let (dma, dma_tape) = run(&env, 0x1000, &["--session"]);
    let (process, process_tape) = run(&local, at, &["--pid", &pid, "--root", "process"]);
    std::hint::black_box(&words);

    // Nothing is left to read, so a replay that opened the target would fail.
    std::fs::remove_dir_all(&mount).unwrap();
    let replay = |env: &Env, id: &str, live: &Value| {
        let (exit, mut report) = env.wb(&["mem", "tape", "compare", id]);
        assert_eq!(exit, 0, "{report}");
        assert_eq!(
            report.as_object_mut().unwrap().remove("tape"),
            Some(json!(id))
        );
        assert_only_envelopes(&report);
        let mut live = live.clone();
        for report in [&mut report, &mut live] {
            for name in ["source", "timing"] {
                assert!(report.as_object_mut().unwrap().remove(name).is_some());
            }
        }
        assert_eq!(report, live);
        report["source"] = Value::Null;
        report["timing"] = Value::Null;
        report
    };
    let dma = replay(&env, &dma_tape, &dma);
    let process = replay(&local, &process_tape, &process);
    assert_eq!(comparison_evidence(&dma), comparison_evidence(&process));
    assert_eq!(dma["rows"][1]["pointer_like"], "0-1", "{dma}");
    env.no_local_provider_was_used();
}

#[test]
fn a_tape_keeps_labels_and_can_be_held_to_the_session_target() {
    let (env, mount) = Env::with_dma_target();
    let args = [
        &["mem", "tape", "record", "--session", "--base", "0x1100"][..],
        &["game.exe+0x140", "--len", "64", "--interval-ms", "0"],
        &["--base-label", "1=matrix=view", "--sample-label", "0=idle"],
    ]
    .concat();
    let taped = env.dma_ok(&mount, &args);
    let id = taped["tape"].as_str().unwrap();
    let compare = [
        "mem",
        "tape",
        "compare",
        id,
        "--same-target",
        "--limit",
        "1",
    ];
    let (exit, report) = env.wb(&compare);
    assert_eq!(exit, 0, "{report}");
    assert_eq!(report["bases"][0].get("label"), None, "{report}");
    assert_eq!(report["bases"][1]["label"], "matrix=view", "{report}");
    assert_eq!(
        report["sample_labels"],
        json!(["idle", null, null]),
        "{report}"
    );
    assert_eq!(report["rows"].as_array().unwrap().len(), 1, "{report}");

    env.change_session(|s| s.process.as_mut().unwrap().pid = 4);
    let (exit, value) = env.wb(&compare);
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    assert_eq!(value["code"], "TapeTargetMismatch", "{value}");
    let (exit, value) = env.wb(&["mem", "tape", "compare", id]);
    assert_eq!(exit, 0, "{value}");
}

#[test]
fn a_tournament_judges_a_recorded_tape_without_its_target() {
    let (env, mount) = Env::with_dma_target();
    let args = [
        &["mem", "tape", "record", "--session", "--base", "0x1100"][..],
        &["game.exe+0x140", "--len", "24", "--width", "4"],
        &["--samples", "2", "--interval-ms", "0"],
        &["--sample-label", "0=idle", "--sample-label", "1=movement"],
    ]
    .concat();
    let taped = env.dma_ok(&mount, &args);
    std::fs::remove_dir_all(&mount).unwrap();

    // The memory of the fake target does not move, so the tape is given points that do.
    let tapes = env.dir.path().join("tapes");
    let mut tape = Tape::load(&tapes, taped["tape"].as_str().unwrap()).unwrap();
    let points = |by: f32| -> Vec<u8> {
        let floats = [1.0 + by, 2.0, 3.0, 4.0, 5.0 + by, 6.0];
        floats.into_iter().flat_map(f32::to_le_bytes).collect()
    };
    for (sample, by) in tape.samples.iter_mut().zip([0.0, 1.0]) {
        sample.took_us = 10;
        sample.reads = vec![Ok(points(0.0)), Ok(points(by))];
    }
    let id = tape.save(&tapes).unwrap();
    let file = env.dir.path().join("request.json");
    let request = json!({"candidates": [
        {"base_index": 0, "kind": "vector_array", "stride": 12, "space": "world"},
        {"base_index": 1, "kind": "vector_array", "stride": 12, "space": "world"},
    ]});
    std::fs::write(&file, request.to_string()).unwrap();
    let (exit, mut report) = env.wb(&["mem", "tape", "tournament", &id, file.to_str().unwrap()]);
    assert_eq!(exit, 0, "{report}");
    assert!(report.as_object_mut().unwrap().remove("source").is_some());
    assert_eq!(
        report,
        json!({
            "ok": true,
            "status": "winner",
            "winner": {"candidate_index": 1, "rule": "vector_array", "tape_id": id},
            "rejections": [{"candidate_index": 0, "reason": "static"}],
        })
    );
    env.no_local_provider_was_used();
}

#[test]
fn a_recorded_tape_is_classified_without_its_target() {
    let (env, mount) = Env::with_dma_target();
    let args = [
        &["mem", "tape", "record", "--session", "--base", "0x1100"][..],
        &["--len", "8", "--samples", "7", "--interval-ms", "0"],
        &["--sample-label", "0=idle", "--sample-label", "1=movement"],
        &["--sample-label", "2=idle", "--sample-label", "3=movement"],
        &["--sample-label", "4=idle"],
        &["--sample-label", "5=camera_rotation"],
        &["--sample-label", "6=camera_rotation"],
    ]
    .concat();
    let taped = env.dma_ok(&mount, &args);
    std::fs::remove_dir_all(&mount).unwrap();

    // The memory of the fake target does not move, so the tape is given a value that does.
    let tapes = env.dir.path().join("tapes");
    let mut tape = Tape::load(&tapes, taped["tape"].as_str().unwrap()).unwrap();
    for (sample, x) in tape.samples.iter_mut().zip([1, 2, 2, 3, 3, 3, 3_u32]) {
        sample.took_us = 10;
        sample.reads = vec![Ok([x.to_le_bytes(), [0; 4]].concat())];
    }
    let id = tape.save(&tapes).unwrap();
    let file = env.dir.path().join("request.json");
    let candidate = |offset: usize| json!({"base_index": 0, "offset": offset, "value_type": "u32", "semantic": "local_player"});
    let request = json!({
        "candidates": [candidate(0), candidate(4)],
        "actions": [{"sample": 1, "direction": "increase"}],
    });
    std::fs::write(&file, request.to_string()).unwrap();
    let before = std::fs::read_dir(&tapes).unwrap().count();
    let (exit, report) = env.wb(&["mem", "tape", "classify", &id, file.to_str().unwrap()]);
    assert_eq!(exit, 0, "{report}");
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["tape_id"], json!(id), "{report}");
    assert_eq!(
        report["classes"],
        json!([{"semantic": "local_player", "status": "winner", "candidate_index": 0}])
    );
    assert_eq!(report["findings"][0]["address"], "0x1100", "{report}");
    assert_eq!(report["findings"][1]["rejection"], "static", "{report}");
    assert_eq!(std::fs::read_dir(&tapes).unwrap().count(), before);
    env.no_local_provider_was_used();
}

#[test]
fn a_comparison_in_a_batch_finds_what_the_single_command_does() {
    let (env, mount) = Env::with_dma_target();
    let file = env.dir.path().join("ops.json");
    let file = file.to_str().unwrap();
    let ops = json!([
        {"id": "p", "op": "ptr", "base": "0x1060", "offsets": ["0x0"], "type": "ptr"},
        {"op": "compare", "bases": ["$p.value", "game.exe+0x140"], "len": 64, "width": 4, "interval_ms": 1, "limit": 2},
    ]);
    std::fs::write(file, ops.to_string()).unwrap();
    let batch = env.dma_ok(&mount, &["mem", "batch", "--session", "--batch-file", file]);
    let single = [
        &["mem", "compare", "--session", "--base", "0x1100"][..],
        &["--base", "game.exe+0x140", "--len", "64", "--width", "4"],
        &["--interval-ms", "1", "--limit", "2"],
    ]
    .concat();
    let mut single = env.dma_ok(&mount, &single);
    let mut inner = batch["results"][1]["value"].clone();
    for name in ["pid", "root", "source"] {
        single.as_object_mut().unwrap().remove(name);
    }
    for report in [&mut single, &mut inner] {
        assert!(report.as_object_mut().unwrap().remove("timing").is_some());
    }
    assert_eq!(inner, single, "{batch}");
    assert_eq!(single["bases"][1]["address"], "0x1140", "{single}");
    assert_eq!(single["rows"].as_array().unwrap().len(), 2, "{single}");
    assert!(single["next_from"].is_string(), "{single}");
}

#[test]
fn a_stale_or_missing_dma_process_is_a_typed_error_for_every_command() {
    let (env, mount) = Env::with_dma_target();
    let process = mount.join("pid").join(REMOTE_PID.to_string());
    std::fs::remove_dir_all(process).unwrap();
    // This test's own pid is as stale, though a process here has it.
    for pid in [REMOTE_PID, std::process::id()] {
        env.change_session(|s| s.process.as_mut().unwrap().pid = pid);
        for (args, ..) in DMA_COMMANDS {
            env.dma_fails(&mount, args, "ProcessNotFound");
        }
    }
    let missing = env.dir.path().join("missing");
    for (args, ..) in DMA_COMMANDS {
        env.dma_fails(&missing, args, "MountUnavailable");
        let (exit, value) = env.wb(args);
        assert_eq!((exit, &value["code"]), (1, &json!("DmaUnavailable")));
    }
    env.change_session(|s| s.process = None);
    for (args, ..) in DMA_COMMANDS {
        env.dma_fails(&mount, args, "SessionNoProcess");
    }
    env.no_local_provider_was_used();
}

#[test]
fn a_local_root_cannot_open_the_process_of_a_dma_session() {
    let (env, mount) = Env::with_dma_target();
    for root in ["process", "configured_bridge"] {
        let read = [
            "mem",
            "read",
            "--session",
            "--addr",
            "0x1130",
            "--root",
            root,
        ];
        env.dma_fails(&mount, &read, "InvalidArgument");
        env.dma_fails(&mount, &["backend", "probe", root], "InvalidArgument");
    }
    // An explicit pid is one of the DMA target's too.
    let pid = REMOTE_PID.to_string();
    let read = [
        "mem", "read", "--pid", &pid, "--addr", "0x1130", "--type", "f32",
    ];
    assert_eq!(env.dma_ok(&mount, &read)["value"], 1.0);
    env.no_local_provider_was_used();
}

#[test]
fn a_dma_session_attaches_to_a_process_of_the_dma_target() {
    let (env, mount) = Env::with_dma_target();
    let pid = REMOTE_PID.to_string();
    env.change_session(|s| s.process = None);
    let before = std::fs::read(env.session_path()).unwrap();

    env.dma_fails(
        &mount,
        &["session", "attach", "--pid", &self::pid()],
        "ProcessNotFound",
    );
    env.dma_mount(&pid, 8);
    env.dma_fails(
        &mount,
        &["session", "attach", "--pid", &pid],
        "KnownBytesMismatch",
    );
    env.dma_fails(
        &mount,
        &["session", "init", "--pid", &pid],
        "KnownBytesMismatch",
    );
    env.dma_fails(
        &mount,
        &["session", "init", "--name", "game.exe"],
        "InvalidArgument",
    );
    assert!(std::fs::read(env.session_path()).unwrap() == before);

    env.dma_mount(&pid, 7);
    for command in ["attach", "init"] {
        let value = env.dma_ok(&mount, &["session", command, "--pid", &pid]);
        assert_eq!(value["process"]["pid"], REMOTE_PID, "{value}");
        assert_eq!(value["process"]["name"], "game.exe", "{value}");
        assert!(value["process"].get("start_time").is_none(), "{value}");
        assert_eq!(value["root_kind"], "dma", "{value}");
    }
    assert_eq!(env.requests(), "");
}

#[test]
fn a_target_probe_in_a_dma_session_looks_only_at_the_dma_target() {
    let (env, mount) = Env::with_dma_target();
    let pid = REMOTE_PID.to_string();
    let value = env.dma_ok(&mount, &["target", "probe", "--pid", &pid]);
    assert_eq!(value["target"]["state"], "ok", "{value}");
    assert_eq!(value["target"]["value"]["name"], "game.exe", "{value}");
    assert_eq!(value["anti_cheat"]["state"], "skipped", "{value}");
    // A process here has this pid.
    let own = self::pid();
    for (args, code) in [
        (["--pid", own.as_str()], "ProcessNotFound"),
        (["--name", "game.exe"], "InvalidArgument"),
    ] {
        let value = env.dma_ok(&mount, &[&["target", "probe"], &args[..]].concat());
        assert_eq!(value["target"]["failure"]["code"], code, "{value}");
        assert_eq!(value["anti_cheat"]["state"], "skipped", "{value}");
    }
}

#[test]
fn a_dump_of_a_dma_session_never_opens_a_local_process() {
    let (env, mount) = Env::with_dma_target();
    let own = pid();
    env.change_session(|s| s.process.as_mut().unwrap().pid = std::process::id());
    for args in [
        &["dump", "run", "game", "--engine", "unreal"][..],
        &["dump", "run", &own, "--engine", "unreal"],
        &["dump", "run", "game", "--pid", &own, "--engine", "unreal"],
    ] {
        env.dma_fails(&mount, args, "DumpUnavailable");
    }
    env.no_local_provider_was_used();
}

/// The game binary that the shipped Unity recipe is for.
const UNITY_BINARY: &str = "70cf467457f22a15dfb1a8707e0ce2fa99eb630ecd891dac6b9335776419249e";

impl Env {
    /// A DMA session on `REMOTE_PID` with a mount that has the synthetic Unity scene.
    fn with_unity_target() -> (Self, PathBuf) {
        Self::with_unity_scene(|_| {})
    }

    fn with_unity_scene(change: impl FnOnce(&mut UnityMemory)) -> (Self, PathBuf) {
        let env = Self::with_dma_scene();
        env.change_session(|s| {
            s.process.as_mut().unwrap().pid = REMOTE_PID;
            s.binary.as_mut().unwrap().sha256 = UNITY_BINARY.into();
        });
        let mut memory = UnityMemory::new();
        memory.hierarchy();
        memory.scene();
        change(&mut memory);

        let mount = env.dir.path().join("mount");
        let process = mount.join("pid").join(REMOTE_PID.to_string());
        std::fs::create_dir_all(&process).unwrap();
        // A file offset is an address, and what comes before the scene reads as zeros.
        let mut file = std::fs::File::create(process.join("memory.pmem")).unwrap();
        file.seek(SeekFrom::Start(BASE)).unwrap();
        file.write_all(&memory.0).unwrap();
        let size = memory.0.len();
        std::fs::write(
            process.join("maps.txt"),
            format!("0x{BASE:x} 0x{size:x} rw private\n"),
        )
        .unwrap();
        let (module, module_size) = (GOM_POINTER - GOM_RVA, GOM_RVA + 8);
        let mut modules =
            format!("UnityPlayer.dll 0x{module:x} 0x{module_size:x} C:\\game\\UnityPlayer.dll\n");
        if let Some((base, size)) = memory.game_assembly() {
            modules +=
                &format!("GameAssembly.dll 0x{base:x} 0x{size:x} C:\\game\\GameAssembly.dll\n");
        }
        std::fs::write(process.join("modules.txt"), modules).unwrap();
        (env, mount)
    }
}

#[test]
fn unity_commands_on_a_dma_session_report_the_scene() {
    let (env, mount) = Env::with_unity_target();
    let hex = |address: u64| format!("0x{address:x}");
    let (view, native) = (hex(VIEW), hex(NATIVE));

    let rva = hex(GOM_RVA);
    let value = env.dma_ok(
        &mount,
        &[
            "mem",
            "unity-gameobjects",
            "--session",
            "--module",
            "UnityPlayer.dll",
            "--rva",
            &rva,
        ],
    );
    assert_eq!(value["ok"], true, "{value}");
    assert_eq!(value["gom_pointer"], hex(GOM_POINTER), "{value}");
    let objects = value["objects"].as_array().unwrap();
    assert_eq!(objects.len(), 1, "{value}");
    assert_eq!(objects[0]["name"], "UnityEntry", "{value}");
    assert_eq!(objects[0]["component_count"], 1, "{value}");
    let components = objects[0]["components"].clone();
    assert_eq!(
        components[0]["managed_type"],
        json!({"name": "EntryBehaviour", "namespace": "Sample.Runtime"}),
        "{value}"
    );

    // Each address comes from the report before it, as a caller would pass it on.
    let object = objects[0]["object"].as_str().unwrap();
    let value = env.dma_ok(
        &mount,
        &["mem", "unity-gameobject", "--session", "--addr", object],
    );
    assert_eq!(value["ok"], true, "{value}");
    assert_eq!(value["object"], object, "{value}");
    assert_eq!(value["name"], "UnityEntry", "{value}");
    assert_eq!(value["component_count"], 1, "{value}");
    assert_eq!(value["components"].as_array().unwrap().len(), 1, "{value}");
    assert_eq!(value["components"], components, "{value}");
    assert_eq!(value["layer"], 5, "{value}");
    assert_eq!(value["tag"], 20001, "{value}");
    assert_eq!(value["active_self"], true, "{value}");

    let value = env.dma_ok(&mount, &["mem", "unity-objects", "--session"]);
    assert_eq!(value["ok"], true, "{value}");
    let objects = value["objects"].as_array().unwrap();
    assert_eq!(objects.len(), 1, "{value}");
    assert_eq!(objects[0]["id"], 42, "{value}");
    assert_eq!(objects[0]["view"], view, "{value}");
    assert_eq!(objects[0]["native_transform"], native, "{value}");

    let found = objects[0]["view"].as_str().unwrap();
    let value = env.dma_ok(
        &mount,
        &["mem", "unity-object", "--session", "--addr", found],
    );
    assert!(value.get("error").is_none(), "{value}");
    assert_eq!(value["view"], view, "{value}");
    assert_eq!(value["native_transform"], native, "{value}");
    assert_eq!(value["hierarchy"]["ok"], true, "{value}");

    let found = value["native_transform"].as_str().unwrap();
    let value = env.dma_ok(
        &mount,
        &["mem", "unity-transform", "--session", "--addr", found],
    );
    assert_eq!(value["ok"], true, "{value}");
    let candidate = &value["candidates"][0];
    assert_eq!(candidate["native_transform"], native, "{value}");
    let head = &candidate["nodes"][0];
    assert_eq!(head["name"], "M_head_1_jnt", "{value}");
    assert_eq!(head["parent"], -1, "{value}");
    assert_eq!(head["translation"], json!([1.0, 2.0, 3.0]), "{value}");

    env.no_local_provider_was_used();
}

#[test]
fn a_memory_batch_reports_unity_objects_like_the_single_commands() {
    let (env, mount) = Env::with_unity_target();
    let file = env.dir.path().join("ops.json");
    let args = [
        "mem",
        "batch",
        "--session",
        "--batch-file",
        file.to_str().unwrap(),
    ];
    let ops = json!([
        {"id": "units", "op": "unity_objects"},
        {"op": "unity_object", "addr": "$units.objects[0].view"},
        {"op": "read", "addr": "0x7fffffff0000"},
        {"op": "unity_objects", "name": "other"},
    ]);
    std::fs::write(&file, ops.to_string()).unwrap();
    let report = env.dma_ok(&mount, &args);
    assert_eq!(report["root"]["kind"], "dma", "{report}");
    assert_eq!(report["succeeded"], 3, "{report}");
    let results = &report["results"];
    let listed = env.dma_ok(&mount, &["mem", "unity-objects", "--session"]);
    assert_eq!(results[0]["value"], listed);
    let view = listed["objects"][0]["view"].as_str().unwrap();
    let object = ["mem", "unity-object", "--session", "--addr", view];
    assert_eq!(results[1]["value"], env.dma_ok(&mount, &object));
    assert_eq!(results[1]["references"][0]["resolved"], view);
    assert_eq!(results[2]["ok"], false, "{report}");
    assert_eq!(results[3]["value"]["objects"], json!([]), "{report}");
    env.no_local_provider_was_used();

    // The recipe of another game has no Unity scene, which only the list needs.
    let (env, other_mount) = Env::with_dma_target();
    let (exit, single) = env.wb_dma(&other_mount, &["mem", "unity-objects", "--session"]);
    assert_eq!(exit, 1, "{single}");
    std::fs::write(
        env.dir.path().join("ops.json"),
        json!([{"op": "unity_objects"}, {"op": "modules"}]).to_string(),
    )
    .unwrap();
    let file = env.dir.path().join("ops.json");
    let args = [
        "mem",
        "batch",
        "--session",
        "--batch-file",
        file.to_str().unwrap(),
    ];
    let report = env.dma_ok(&other_mount, &args);
    assert_eq!(report["succeeded"], 1, "{report}");
    assert_failed_result(&report["results"][0]);
    for field in ["code", "message", "fix"] {
        assert_eq!(report["results"][0][field], single[field], "{report}");
    }
}

/// Run with `--nocapture` for the sizes.
#[test]
fn one_batch_reports_64_unity_objects_like_65_commands() {
    const UNITS: usize = 64;
    let (env, mount) = Env::with_unity_scene(|memory| memory.crowd(UNITS as u64));
    let calls = std::cell::Cell::new(0);
    // Each call starts the helper once, which opens the target once.
    let run = |args: &[&str]| {
        calls.set(calls.get() + 1);
        let out = env
            .command(args)
            .env("MAKINGREST_DMA_ROOT", &mount)
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(out.status.success(), "{args:?}: {value}");
        (value, out.stdout.len())
    };

    let (listed, mut single_bytes) = run(&["mem", "unity-objects", "--session", "--limit", "64"]);
    let views = listed["objects"].as_array().unwrap();
    assert_eq!(views.len(), UNITS);
    let singles: Vec<Value> = views
        .iter()
        .map(|entry| {
            let view = entry["view"].as_str().unwrap();
            let (object, bytes) = run(&["mem", "unity-object", "--session", "--addr", view]);
            single_bytes += bytes;
            object
        })
        .collect();
    let single_calls = calls.replace(0);

    let file = env.dir.path().join("ops.json");
    let batch = |ops: Value| {
        std::fs::write(&file, ops.to_string()).unwrap();
        let file = file.to_str().unwrap();
        run(&["mem", "batch", "--session", "--batch-file", file])
    };
    let (report, batch_bytes) = batch(json!([
        {"id": "units", "op": "unity_objects", "limit": UNITS, "select": ["view_count"]},
        {"op": "unity_object", "addr": "$units.objects[*].view", "select": [
            "view", "native_transform", "hierarchy.nodes[0].name", "hierarchy.nodes[0].translation",
        ]},
    ]));
    let batch_calls = calls.get();

    assert_eq!((single_calls, batch_calls), (UNITS + 1, 1));
    let fewer = 100.0 * (1.0 - batch_calls as f64 / single_calls as f64);
    assert_eq!(format!("{fewer:.2}"), "98.46");
    assert_eq!(report["root"]["kind"], "dma");
    assert_eq!(report["succeeded"], 2, "{report}");
    let results = &report["results"];
    assert_eq!(results[0]["value"], json!({"view_count": UNITS}));
    assert_eq!(results[1]["references"][0]["count"], UNITS);
    assert_eq!(results[1]["value"]["succeeded"], UNITS);
    // Nothing but the selected parts, and those are what the single commands report.
    let rows: Vec<Value> = singles
        .iter()
        .enumerate()
        .map(|(index, object)| {
            let node = &object["hierarchy"]["nodes"][0];
            assert_eq!(node["name"], format!("unit_{index}"));
            assert_eq!(node["translation"], json!([index as f64, 2.0, 3.0]));
            json!({"index": index, "ok": true, "value": {
                "view": object["view"],
                "native_transform": object["native_transform"],
                "hierarchy.nodes[0].name": node["name"],
                "hierarchy.nodes[0].translation": node["translation"],
            }})
        })
        .collect();
    assert_eq!(results[1]["value"]["items"], json!(rows));

    let (whole, whole_bytes) = batch(json!([
        {"id": "units", "op": "unity_objects", "limit": UNITS},
        {"op": "unity_object", "addr": "$units.objects[*].view"},
    ]));
    assert_eq!(whole["results"][0]["value"], listed);
    for (item, object) in whole["results"][1]["value"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .zip(&singles)
    {
        assert_eq!(&item["value"], object);
    }
    println!(
        "calls: {single_calls} single, {batch_calls} batch ({fewer:.2}% fewer); printed bytes: \
         {single_bytes} single, {whole_bytes} batch, {batch_bytes} batch with select; compact \
         JSON: {} batch, {} with select",
        whole.to_string().len(),
        report.to_string().len()
    );
    assert!(batch_bytes * 4 < single_bytes);
    assert!(batch_bytes * 4 < whole_bytes);
    env.no_local_provider_was_used();
}

/// The words of a scene in this test's own process, with its pointers moved along.
fn local_scene(memory: &UnityMemory) -> Vec<u64> {
    let scene = BASE..BASE + memory.0.len() as u64;
    let mut words: Vec<u64> = memory
        .0
        .as_chunks::<8>()
        .0
        .iter()
        .map(|word| u64::from_le_bytes(*word))
        .collect();
    let moved = words.as_ptr() as u64;
    for word in &mut words {
        if scene.contains(word) {
            *word = *word - BASE + moved;
        }
    }
    words
}

/// Makes the addresses of a report on `len` bytes at `moved` those of the scene at `BASE`.
fn move_back(value: &mut Value, moved: u64, len: u64) {
    match value {
        Value::String(text) => {
            let number = text
                .strip_prefix("0x")
                .and_then(|digits| u64::from_str_radix(digits, 16).ok());
            if let Some(number) = number
                && (moved..moved + len).contains(&number)
            {
                *text = format!("0x{:x}", number - moved + BASE);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| move_back(v, moved, len)),
        Value::Object(fields) => fields.values_mut().for_each(|v| move_back(v, moved, len)),
        _ => {}
    }
}

/// A managed object with inherited, static, generic, array, enum and struct fields, and one
/// without a name.
fn managed_object(memory: &mut UnityMemory) -> u64 {
    const INT: u32 = 0x08 << 16;
    const VALUE: u32 = 0x11 << 16;
    let list = memory.class("System.Collections.Generic", "List`1", 0);
    let generic = memory.allocate(0x20);
    memory.pointer(generic + 0x18, list);
    memory.pointer(list + 0x60, generic);
    let element = memory.managed_type(INT, 3);
    let base = memory.class("", "BaseUnit", 0);
    let class = memory.class("Game", "Unit", base);
    let string = memory.allocate(0x20);
    memory.put(string + 0x10, &2i32.to_le_bytes());
    memory.put(string + 0x14, &[0x48, 0, 0xe9, 0]);
    memory.fields(base, &[("health", 0x10, INT, 3), ("", 0x14, INT, 3)]);
    memory.fields(
        class,
        &[
            ("health", 0x18, INT, 3),
            ("items", 0x20, 0x15 << 16, generic),
            ("slots", 0x28, 0x1d << 16, element),
            ("cache", -1, INT | 0x10, 3),
            ("title", 0x30, 0x0e << 16, 0),
            ("owner", 0x38, 0x12 << 16, 0),
            ("broken", 0x40, 0x0e << 16, 0),
            ("mode", 0x48, VALUE, 0),
            ("spot", 0x50, VALUE, 0),
            ("unresolved", 0x50, VALUE, 5),
            ("names", 0x80, 0x1d << 16, 0),
            ("modes", 0x88, 0x1d << 16, 0),
            ("spots", 0x90, 0x1d << 16, 0),
            ("list", 0x98, 0x15 << 16, 0),
            ("bad_list", 0xa0, 0x15 << 16, 0),
            ("count", 0, INT | 0x10, 3),
            ("motto", 0x8, 0x0e << 16 | 0x10, 0),
            ("all", 0x10, 0x15 << 16 | 0x10, 0),
            ("bad_static", 0x18, 0x0e << 16 | 0x10, 0),
            ("map", 0xa8, 0x15 << 16, 0),
            ("bad_map", 0xb0, 0x15 << 16, 0),
        ],
    );
    let system = memory.class("System", "Object", 0);
    let value = memory.class("System", "ValueType", system);
    let parent = memory.class("System", "Enum", value);
    const SIZES: (u64, u64) = (0xf8, 0x100);
    memory.sizes(system, SIZES, 0x10, 0, 0);
    memory.sizes(value, SIZES, 0x10, 0, 0);
    let (mut mode, mut spot) = (0, 0);
    for (index, name, parent) in [(7, "\u{e000}a", parent), (8, "Spot", value)] {
        let inline = memory.class("Game", name, parent);
        memory.fields(
            inline,
            &[
                ("value__", 0x10, 0x06 << 16, 0),
                ("None", 0, VALUE | 0x50, 4),
            ],
        );
        let ty = memory.own_type(inline, VALUE, 4);
        memory.field_type(class, index, ty);
        if name == "Spot" {
            let inner = memory.class("Game", "Inner", value);
            memory.fields(
                inner,
                &[("x", 0x10, INT, 3), ("broken", 0x18, 0x0e << 16, 0)],
            );
            let inner = memory.own_type(inner, VALUE, 6);
            memory.fields(
                inline,
                &[
                    ("id", 0x10, 0x06 << 16, 0),
                    ("None", 0, VALUE | 0x50, 4),
                    ("label", 0x18, 0x0e << 16, 0),
                    ("mode", 0x20, VALUE, 0),
                    ("inner", 0x28, VALUE, 0),
                    ("owner", 0x38, 0x12 << 16, 0),
                    ("made", 0, INT | 0x10, 3),
                ],
            );
            memory.field_type(inline, 3, mode);
            memory.field_type(inline, 4, inner);
            memory.sizes(inline, SIZES, 0x40, 0, 0);
            spot = ty;
        } else {
            mode = ty;
        }
    }
    // The elements of each array begin 8 bytes before the end of a page.
    let text = memory.managed_type(0x0e << 16, 0);
    let arrays = [(2, element), (10, text), (11, mode), (12, spot)].map(|(index, element)| {
        let ty = memory.managed_type(0x1d << 16, element);
        memory.field_type(class, index, ty);
        let array_class = memory.class("", "Item[]", 0);
        memory.own_type(array_class, 0x1d << 16, element);
        if index == 12 {
            memory.sizes(array_class, SIZES, 0x20, 0x30, -1);
        }
        let end = (memory.0.len() + 0x28).next_multiple_of(0x1000);
        memory.0.resize(end + 0x100, 0);
        let array = memory.instance_at(BASE + end as u64 - 0x28, array_class);
        memory.pointer(array + 0x18, if index == 2 { 65 } else { 5 });
        array
    });
    for index in 0..65u8 {
        memory.put(arrays[0] + 0x20 + u64::from(index) * 4, &[index]);
    }
    for (index, pointer) in [(0, string), (2, 0x13), (4, string)] {
        memory.pointer(arrays[1] + 0x20 + index * 8, pointer);
    }
    memory.put(arrays[2] + 0x20, &[1, 0, 2, 0, 3, 0, 4, 0, 0xff, 0xff]);
    // A list of strings with a bad one, and one whose size is more than its capacity.
    for (index, text) in [(0, string), (1, 0x13), (4, string)] {
        let spot = arrays[3] + 0x20 + index * 0x30;
        memory.put(spot, &[index as u8 + 1]);
        memory.pointer(spot + 8, text);
        memory.put(spot + 0x18, &[index as u8 + 11]);
    }
    let (list_class, generic) = memory.list_class(system, text);
    let ty = memory.managed_type(0x15 << 16, generic);
    let words: Vec<u8> = [string, 0x13, string]
        .into_iter()
        .flat_map(u64::to_le_bytes)
        .collect();
    let lists = [(13, 2), (14, 4)].map(|(index, size)| {
        memory.field_type(class, index, ty);
        memory.list(list_class, text, size, 3, &words).0
    });
    let ty = memory.managed_type(0x15 << 16 | 0x10, generic);
    memory.field_type(class, 17, ty);
    let statics = memory.statics(class, 0x20);
    memory.put(statics, &(-6i32).to_le_bytes());
    for (offset, pointer) in [(0x8, string), (0x10, lists[0]), (0x18, 0x13)] {
        memory.pointer(statics + offset, pointer);
    }
    // A dictionary with a bad value and a free entry, and one whose free list has one in use.
    let map_class = memory.dictionary_class([system, value], [element, text], 0x10, 0x18);
    let ty = memory.managed_type(0x15 << 16, map_class.generic);
    let entries: Vec<u8> = [(1, 7, string), (-1, 8, 0x13), (2, 9, 0x13)]
        .into_iter()
        .flat_map(|(hash, key, value)| {
            let links = [hash, -1, key, 0].map(i32::to_le_bytes);
            [links.as_flattened(), &u64::to_le_bytes(value)].concat()
        })
        .collect();
    let maps = [(19, 1), (20, 0)].map(|(index, free_list)| {
        memory.field_type(class, index, ty);
        memory
            .dictionary(&map_class, [3, 1, free_list], 3, &entries)
            .0
    });
    // The last name is right at the end of the memory, which is that of a page.
    let array = memory.field_array(class);
    let end = memory.0.len().next_multiple_of(0x1000);
    memory.0.resize(end, 0);
    let name = BASE + end as u64 - 6;
    memory.put(name, b"cache\0");
    memory.pointer(array + 3 * 0x28, name);
    let object = memory.instance_at(ENTRY_CLASS + 0x180, class);
    memory.put(object + 0x10, &(-5i32).to_le_bytes());
    memory.pointer(object + 0x30, string);
    memory.pointer(object + 0x38, object);
    memory.pointer(object + 0x40, 0x13);
    memory.put(object + 0x48, &(-2i16).to_le_bytes());
    // The struct is at 0x50, and the one in it at 0x68.
    memory.put(object + 0x50, &9i16.to_le_bytes());
    memory.pointer(object + 0x58, string);
    memory.put(object + 0x60, &3i16.to_le_bytes());
    memory.put(object + 0x68, &(-4i32).to_le_bytes());
    memory.pointer(object + 0x70, 0x13);
    memory.pointer(object + 0x78, object);
    for (offset, array) in [0x28, 0x80, 0x88, 0x90].into_iter().zip(arrays) {
        memory.pointer(object + offset, array);
    }
    for (offset, list) in [0x98, 0xa0].into_iter().zip(lists) {
        memory.pointer(object + offset, list);
    }
    for (offset, map) in [0xa8, 0xb0].into_iter().zip(maps) {
        memory.pointer(object + offset, map);
    }
    object
}

#[test]
fn managed_fields_read_the_same_from_a_process_and_through_dma() {
    let mut object = 0;
    let (env, mount) = Env::with_unity_scene(|memory| object = managed_object(memory));
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    assert_eq!(managed_object(&mut memory), object);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let pid = pid();

    let at = format!("0x{object:x}");
    let dma = env.dma_ok(
        &mount,
        &["mem", "unity-managed", "--session", "--addr", &at],
    );
    let at = format!("0x{:x}", object - BASE + moved);
    let args = [
        "mem",
        "unity-managed",
        "--pid",
        &pid,
        "--root",
        "process",
        "--addr",
        &at,
    ];
    let mut local = Env::new().dma_ok(&mount, &args);
    move_back(&mut local, moved, memory.0.len() as u64);
    std::hint::black_box(&words);

    for key in [
        "ok", "object", "class", "type", "classes", "fields", "values",
    ] {
        assert_eq!(local[key], dma[key], "{key}");
    }
    assert_eq!(dma["ok"], true, "{dma}");
    assert_eq!(dma["type"], json!({"name": "Unit", "namespace": "Game"}));
    assert_eq!(dma["field_count"], 23, "{dma}");
    assert_eq!(dma["field_errors"], 1, "{dma}");
    let fields = &dma["fields"];
    assert_eq!(fields[0]["declaring_class"]["name"], "BaseUnit", "{dma}");
    assert_eq!(fields[1]["name_error"]["stage"], "managed_field_name");
    assert_eq!(fields[2]["name"], "health", "{dma}");
    assert_eq!(fields[3]["type"]["class"]["name"], "List`1", "{dma}");
    assert_eq!(fields[4]["type"]["element"]["kind"], "i4", "{dma}");
    assert_eq!(fields[5]["name"], "cache", "{dma}");
    assert_eq!(fields[5]["placement"], "thread_static", "{dma}");
    assert_eq!(fields[0]["value"], -5, "{dma}");
    assert_eq!(fields[3]["value_state"], "generic_kind_unknown", "{dma}");
    let slots = &fields[4]["value"];
    assert_eq!(slots["length"], 65, "{dma}");
    assert_eq!(slots["returned"], 64, "{dma}");
    assert_eq!(slots["truncated"], true, "{dma}");
    assert_eq!(slots["items"][63], json!({"index": 63, "value": 63}));
    assert_eq!(fields[5]["value_state"], "thread_static", "{dma}");
    assert_eq!(fields[6]["value"]["text"], "H\u{e9}", "{dma}");
    assert_eq!(fields[7]["value"]["address"], dma["object"], "{dma}");
    assert_eq!(fields[7]["value"]["managed_type"], dma["type"], "{dma}");
    assert_eq!(fields[8]["value_error"]["stage"], "managed_string", "{dma}");
    assert_eq!(fields[9]["value"]["value"], -2, "{dma}");
    assert_eq!(fields[9]["value"]["enum_type"]["name"], "\u{e000}a");
    let spot = &fields[10]["value"];
    assert_eq!(spot["struct_type"]["name"], "Spot", "{dma}");
    let members = &spot["fields"];
    assert_eq!(members[0]["value"], 9, "{dma}");
    assert_eq!(members[1]["value_state"], "literal", "{dma}");
    assert_eq!(members[2]["value"]["text"], "H\u{e9}", "{dma}");
    assert_eq!(members[3]["value"]["value"], 3, "{dma}");
    let inner = &members[4]["value"];
    assert_eq!(inner["struct_type"]["name"], "Inner", "{dma}");
    assert_eq!(inner["fields"][0]["value"], -4, "{dma}");
    let error = &inner["fields"][1]["value_error"];
    assert_eq!(error["stage"], "managed_string", "{dma}");
    assert_eq!(members[5]["value"]["address"], dma["object"], "{dma}");
    assert_eq!(members[6]["value_state"], "static_unavailable", "{dma}");
    assert_eq!(fields[11]["value_state"], "value_type_unresolved", "{dma}");
    let texts = &fields[12]["value"];
    assert_eq!(texts["item_errors"], 1, "{dma}");
    assert_eq!(texts["items"][1], json!({"index": 1, "value": null}));
    assert_eq!(texts["items"][2]["error"]["stage"], "managed_string");
    assert_eq!(texts["items"][4]["value"]["text"], "H\u{e9}", "{dma}");
    let modes = &fields[13]["value"]["items"];
    assert_eq!(modes[4]["value"]["value"], -1, "{dma}");
    assert_eq!(modes[4]["value"]["enum_type"]["name"], "\u{e000}a");
    let spots = &fields[14]["value"];
    assert_eq!(spots["element_size"], 0x30, "{dma}");
    assert_eq!(spots["returned"], 5, "{dma}");
    for (index, id) in [(0, 1), (1, 2), (2, 0), (3, 0), (4, 5)] {
        let members = &spots["items"][index]["value"]["fields"];
        assert_eq!(members[0]["value"], id, "{dma}");
        let x = &members[4]["value"]["fields"][0]["value"];
        assert_eq!(*x, if id == 0 { 0 } else { id + 10 }, "{dma}");
        assert_eq!(members[6]["value_state"], "static", "{dma}");
        let text = &members[2];
        match index {
            1 => assert_eq!(text["value_error"]["stage"], "managed_string"),
            2 | 3 => assert_eq!(text["value"], Value::Null),
            _ => assert_eq!(text["value"]["text"], "H\u{e9}", "{dma}"),
        }
    }
    let list = &fields[15]["value"];
    assert_eq!(list["managed_type"]["name"], "List`1", "{dma}");
    assert_eq!(list["length"], 2, "{dma}");
    assert_eq!(list["capacity"], 3, "{dma}");
    assert_eq!(list["returned"], 2, "{dma}");
    assert_eq!(list["items"][0]["value"]["text"], "H\u{e9}", "{dma}");
    assert_eq!(list["items"][1]["error"]["stage"], "managed_string");
    let error = &fields[16]["value_error"];
    assert_eq!(error["stage"], "managed_list_size", "{dma}");
    assert_eq!(error["list"]["count"], 4, "{dma}");
    assert_eq!(error["list"]["capacity"], 3, "{dma}");
    assert_eq!(fields[17]["placement"], "static", "{dma}");
    assert_eq!(fields[17]["value"], -6, "{dma}");
    assert_eq!(fields[18]["value"]["text"], "H\u{e9}", "{dma}");
    assert_eq!(fields[19]["value"], *list, "{dma}");
    let error = &fields[20]["value_error"];
    assert_eq!(error["stage"], "managed_string", "{dma}");
    let map = &fields[21]["value"];
    assert_eq!(map["managed_type"]["name"], "Dictionary`2", "{dma}");
    assert_eq!(map["length"], 2, "{dma}");
    assert_eq!(map["capacity"], 3, "{dma}");
    assert_eq!(map["returned"], 2, "{dma}");
    assert_eq!(map["items"][0]["key"], 7, "{dma}");
    assert_eq!(map["items"][0]["value"]["text"], "H\u{e9}", "{dma}");
    assert_eq!(map["items"][1]["index"], 2, "{dma}");
    assert_eq!(map["items"][1]["key"], 9, "{dma}");
    let error = &map["items"][1]["value_error"];
    assert_eq!(error["stage"], "managed_string", "{dma}");
    let error = &fields[22]["value_error"];
    assert_eq!(error["stage"], "managed_dictionary_free_list", "{dma}");
    assert_eq!(error["dictionary"]["length"], 2, "{dma}");
    assert_eq!(
        dma["values"],
        json!({"decoded": 16, "metadata_only": 3, "errors": 4})
    );
    env.no_local_provider_was_used();
}

#[test]
fn a_managed_batch_reads_the_same_from_a_process_and_through_dma() {
    let mut object = 0;
    let (env, mount) = Env::with_unity_scene(|memory| object = managed_object(memory));
    let file = env.dir.path().join("ops.json");
    let file = file.to_str().unwrap();
    let run = |env: &Env, object: u64, target: &[&str]| {
        let ops = json!([
            // The field `owner` of the object, which is the object itself.
            {"id": "slot", "op": "read", "addr": object + 0x38, "type": "ptr"},
            {"id": "unit", "op": "unity_managed", "addr": "$slot.value"},
            {"op": "unity_managed", "addr": object, "select": ["type", "fields[6].value.text", "fields[10].value"]},
            {"op": "unity_managed", "addr": "$unit.fields[*].value.address", "select": ["object", "type.name"]},
        ]);
        std::fs::write(file, ops.to_string()).unwrap();
        let args = [&["mem", "batch", "--batch-file", file], target].concat();
        let report = env.dma_ok(&mount, &args);
        assert_eq!(report["succeeded"], 4, "{report}");
        report
    };
    let dma = run(&env, object, &["--session"]);
    let at = format!("0x{object:x}");
    let single = env.dma_ok(
        &mount,
        &["mem", "unity-managed", "--session", "--addr", &at],
    );

    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    assert_eq!(managed_object(&mut memory), object);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let target = ["--pid", &pid(), "--root", "process"];
    let mut local = run(&Env::new(), object - BASE + moved, &target);
    move_back(&mut local, moved, memory.0.len() as u64);
    std::hint::black_box(&words);

    assert_eq!(dma["root"]["kind"], "dma", "{dma}");
    assert_eq!(local["root"]["kind"], "process", "{local}");
    let results = &dma["results"];
    assert_eq!(results[1]["value"], single);
    let part = &results[2]["value"];
    assert_eq!(part["type"], single["type"]);
    assert_eq!(part["fields[6].value.text"], "H\u{e9}");
    assert_eq!(part["fields[10].value"], single["fields"][10]["value"]);
    // Only the fields that hold a reference, a string or a collection have an address.
    let each = &results[3]["value"];
    assert_eq!(each["count"], 23, "{each}");
    assert_eq!(each["items"][0]["code"], "BadReference", "{each}");
    assert_eq!(
        each["items"][7]["value"],
        json!({"object": at, "type.name": "Unit"})
    );
    for index in 1..4 {
        assert_eq!(local["results"][index]["value"], results[index]["value"]);
    }
    env.no_local_provider_was_used();
}

impl Env {
    /// Takes a snapshot of a managed object. Returns the report and the file.
    #[track_caller]
    fn unity_snapshot(
        &self,
        mount: &Path,
        tag: &str,
        object: u64,
        more: &[&str],
    ) -> (Value, Value) {
        let at = format!("0x{object:x}");
        let args = ["mem", "unity-snapshot", "--tag", tag, "--addr", &at];
        let report = self.dma_ok(mount, &[&args, more].concat());
        let file = std::fs::read(report["path"].as_str().unwrap()).unwrap();
        (report, serde_json::from_slice(&file).unwrap())
    }
}

/// Writes to the memory of the DMA target.
fn write_remote(mount: &Path, address: u64, bytes: &[u8]) {
    let mut file = std::fs::File::options()
        .write(true)
        .open(remote_memory(mount))
        .unwrap();
    file.seek(SeekFrom::Start(address)).unwrap();
    file.write_all(bytes).unwrap();
}

fn remote_memory(mount: &Path) -> PathBuf {
    let process = mount.join("pid").join(REMOTE_PID.to_string());
    process.join("memory.pmem")
}

#[test]
fn a_managed_snapshot_is_the_same_from_a_process_and_through_dma() {
    let mut object = 0;
    let (env, mount) = Env::with_unity_scene(|memory| object = managed_object(memory));
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    assert_eq!(managed_object(&mut memory), object);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let pid = pid();
    let parts = [
        "--select",
        "type",
        "fields[6].value.text",
        "fields[21].value",
    ];
    for select in [&[][..], &parts] {
        let (report, dma) =
            env.unity_snapshot(&mount, "a", object, &[&["--session"], select].concat());
        assert_eq!(report["provider"], "dma", "{report}");
        assert_eq!(report["kind"], "unity_managed", "{report}");
        assert_eq!(report["missing"], json!([]), "{report}");
        let target = ["--pid", &pid, "--root", "process"];
        let (report, mut local) = Env::new().unity_snapshot(
            &mount,
            "a",
            object - BASE + moved,
            &[&target, select].concat(),
        );
        assert_eq!(report["provider"], "process", "{report}");
        assert!(report["process_start_time"].is_u64(), "{report}");
        move_back(&mut local, moved, memory.0.len() as u64);
        for key in [
            "schema", "kind", "object", "class", "type", "complete", "selected",
        ] {
            assert!(!dma[key].is_null(), "{key}");
            assert_eq!(local[key], dma[key], "{key}");
        }
    }
    std::hint::black_box(&words);
    env.no_local_provider_was_used();
}

#[test]
fn managed_snapshots_of_a_dma_target_are_compared() {
    let mut object = 0;
    let (env, mount) = Env::with_unity_scene(|memory| object = managed_object(memory));
    let take = |tag: &str, at: u64| env.unity_snapshot(&mount, tag, at, &["--session"]);
    let diff = |before: &str, after: &str| {
        let args = ["mem", "unity-diff", "--before", before, "--after", after];
        env.dma_ok(&mount, &args)
    };
    take("before", object);
    take("same", object);
    let same = diff("before", "same");
    assert_eq!((&same["ok"], &same["empty"]), (&json!(true), &json!(true)));
    assert_eq!(same["result"]["launch"], "unverified", "{same}");
    assert!(same["warning"].is_string(), "{same}");

    write_remote(&mount, object + 0x18, &77i32.to_le_bytes());
    take("after", object);
    let changed = diff("before", "after");
    assert_eq!(changed["empty"], false, "{changed}");
    assert_eq!(changed["result"]["change_count"], 1, "{changed}");
    let change = &changed["result"]["changes"][0];
    assert_eq!(change["kind"], "changed", "{changed}");
    assert_eq!(change["path"][1]["name"], "health", "{changed}");
    assert_eq!(change["after"], 77, "{changed}");

    // Another object of the class.
    let mut class = [0; 8];
    let mut file = std::fs::File::open(remote_memory(&mount)).unwrap();
    file.seek(SeekFrom::Start(object)).unwrap();
    std::io::Read::read_exact(&mut file, &mut class).unwrap();
    let other = object + 0x20;
    write_remote(&mount, other, &class);
    take("other", other);
    let replaced = diff("before", "other");
    assert_eq!(replaced["ok"], false, "{replaced}");
    assert_eq!(replaced["empty"], false, "{replaced}");
    assert_eq!(
        replaced["result"]["replaced"]["after"]["object"],
        format!("0x{other:x}")
    );
    assert_eq!(replaced["result"]["changes"], json!([]), "{replaced}");

    // Snapshots of raw memory share the tags, but neither command takes those of the other.
    env.dma_ok(&mount, &["mem", "snap", "--session", "--tag", "raw"]);
    for command in ["unity-diff", "diff"] {
        for (before, after) in [("before", "raw"), ("raw", "before")] {
            let args = ["mem", command, "--before", before, "--after", after];
            env.dma_fails(&mount, &args, "SnapshotKindMismatch");
        }
    }
    env.no_local_provider_was_used();
}

/// A managed component with a native one, whose GameObject is in a loaded scene.
fn native_object(memory: &mut UnityMemory) -> u64 {
    let system = memory.class("System", "Object", 0);
    let engine = memory.class("UnityEngine", "Object", system);
    memory.fields(engine, &[("m_CachedPtr", 0x10, 0x18 << 16, 0)]);
    let component = memory.class("UnityEngine", "Component", engine);
    let class = memory.class("Game", "Unit", component);
    memory.fields(class, &[("health", 0x18, 0x08 << 16, 0)]);
    let native = memory.allocate(0x40);
    memory.put(native + 8, &(-70i32).to_le_bytes());
    let [owner, components, transform] = [0x60, 0x20, 0xb0].map(|size| memory.allocate(size));
    memory.pointer(owner + 0x20, components);
    memory.put(owner + 0x30, &2u32.to_le_bytes());
    memory.pointer(components + 8, transform);
    memory.pointer(components + 0x18, native);
    memory.pointer(native + 0x20, owner);
    memory.transforms(&[(transform, owner, -1)]);
    let scene = memory.unity_scene(-5, "Battle", "", 1, 2);
    memory.pointer(transform + 0x88, scene);
    let object = memory.instance(class);
    memory.pointer(object + 0x10, native);
    memory.allocate(0x200);
    object
}

#[test]
fn a_managed_watch_is_the_same_from_a_process_and_through_dma() {
    let mut object = 0;
    let (env, mount) = Env::with_unity_scene(|memory| object = native_object(memory));
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    assert_eq!(native_object(&mut memory), object);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let watch = |env: &Env, object: u64, target: &[&str]| {
        let at = format!("0x{object:x}");
        let args = ["mem", "unity-watch", "--frames", "3", "--addr", &at];
        env.dma_ok(&mount, &[&args, target].concat())
    };
    let pid = pid();
    for select in [&[][..], &["--select", "fields[1].value"]] {
        let dma = watch(&env, object, &[&["--session"], select].concat());
        assert_eq!(dma["provider"], "dma", "{dma}");
        assert_eq!(dma["warning"], Value::Null, "{dma}");
        assert_eq!(dma["interval_ms"], 0, "{dma}");
        assert_eq!(
            dma["result"]["events"],
            json!({"baseline": 1, "unchanged": 2})
        );
        let identity = &dma["result"]["frames"][2]["identity"];
        assert_eq!(identity["native"]["instance_id"], -70, "{dma}");
        assert_eq!(identity["scene"]["handle"], -5, "{dma}");
        assert_eq!(identity["scene"]["loading_state"], 2, "{dma}");
        assert_eq!(dma["result"]["scene_unknown"], 0, "{dma}");

        let target = ["--pid", &pid, "--root", "process"];
        let mut local = watch(
            &Env::new(),
            object - BASE + moved,
            &[&target, select].concat(),
        );
        assert_eq!(local["provider"], "process", "{local}");
        assert!(local["process_start_time"].is_u64(), "{local}");
        move_back(&mut local, moved, memory.0.len() as u64);
        let untimed = |report: &Value| {
            let mut result = report["result"].clone();
            for frame in result["frames"].as_array_mut().unwrap() {
                let frame = frame.as_object_mut().unwrap();
                for key in ["started_at", "taken_at"] {
                    assert!(frame.remove(key).unwrap().is_u64());
                }
            }
            result
        };
        assert_eq!(untimed(&local), untimed(&dma));
    }
    std::hint::black_box(&words);

    // The object has no native one any more, and then no class.
    write_remote(&mount, object + 0x10, &[0; 8]);
    let gone = watch(&env, object, &["--session"]);
    assert_eq!(gone["result"]["terminated"]["reason"], "native_null");
    assert!(gone["warning"].is_string(), "{gone}");
    write_remote(&mount, object, &[0; 8]);
    let at = format!("0x{object:x}");
    let args = [
        "mem",
        "unity-watch",
        "--session",
        "--frames",
        "3",
        "--addr",
        &at,
    ];
    env.dma_fails(&mount, &args, "ManagedObjectUnreadable");
    env.no_local_provider_was_used();
}

/// An object that has `native_object` as `unit`, another of its own class as `next`, which refers
/// back to it, and an array of all three and a null.
fn linked_objects(memory: &mut UnityMemory) -> u64 {
    const CLASS: u32 = 0x12 << 16;
    const ARRAY: u32 = 0x1d << 16;
    let unit = native_object(memory);
    let system = memory.class("System", "Object", 0);
    let element = memory.managed_type(CLASS, 5);
    let class = memory.class("Game", "Link", system);
    let fields = [
        ("unit", 0x10, CLASS, 5),
        ("next", 0x18, CLASS, 5),
        ("all", 0x20, ARRAY, element),
    ];
    memory.fields(class, &fields);
    let [object, next] = [0; 2].map(|_| memory.instance(class));
    let array_class = memory.class("Game", "Link[]", system);
    memory.own_type(array_class, ARRAY, element);
    let array = memory.instance(array_class);
    memory.pointer(array + 0x18, 4);
    for (address, value) in [
        (object + 0x10, unit),
        (object + 0x18, next),
        (object + 0x20, array),
        (next + 0x18, object),
        (array + 0x20, unit),
        (array + 0x30, next),
        (array + 0x38, object),
    ] {
        memory.pointer(address, value);
    }
    memory.allocate(0x200);
    object
}

#[test]
fn managed_references_are_the_same_from_a_process_and_through_dma() {
    let mut object = 0;
    let (env, mount) = Env::with_unity_scene(|memory| object = linked_objects(memory));
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    assert_eq!(linked_objects(&mut memory), object);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let refs = |env: &Env, object: u64, target: &[&str]| {
        let at = format!("0x{object:x}");
        env.dma_ok(
            &mount,
            &[&["mem", "unity-refs", "--addr", &at], target].concat(),
        )
    };
    let dma = refs(&env, object, &["--session"]);
    assert_eq!(dma["provider"], "dma", "{dma}");
    assert_eq!(dma["warning"], Value::Null, "{dma}");
    let result = &dma["result"];
    assert_eq!(result["depth"], 2, "{dma}");
    assert_eq!(result["complete"], true, "{dma}");
    let edges = result["edges"].as_array().unwrap();
    let labels: Vec<_> = edges.iter().map(|edge| &edge["label"]).collect();
    assert_eq!(
        labels,
        ["unit", "next", "all", "all[0]", "all[2]", "all[3]", "next"]
    );
    assert_eq!(result["nodes"].as_array().unwrap().len(), 4, "{dma}");
    let unit = &result["nodes"][1];
    assert_eq!(unit["type"]["name"], "Unit", "{dma}");
    assert_eq!(unit["lifetime"]["native"]["instance_id"], -70, "{dma}");
    assert_eq!(unit["lifetime"]["scene"]["handle"], -5, "{dma}");

    let pid = pid();
    let target = ["--pid", &pid, "--root", "process"];
    let mut local = refs(&Env::new(), object - BASE + moved, &target);
    assert_eq!(local["provider"], "process", "{local}");
    move_back(&mut local, moved, memory.0.len() as u64);
    assert_eq!(local["result"], *result);
    std::hint::black_box(&words);

    // The unit is destroyed, which leaves the rest. Then the first object has no class.
    let unit = memory.word(object + 0x10);
    write_remote(&mount, unit + 0x10, &[0; 8]);
    let gone = refs(&env, object, &["--session"]);
    let error = &gone["result"]["nodes"][1]["error"];
    assert_eq!(error["code"], "ManagedObjectNativeNull", "{gone}");
    assert!(gone["warning"].is_string(), "{gone}");
    assert_eq!(gone["result"]["edges"], result["edges"]);
    write_remote(&mount, object, &[0; 8]);
    let at = format!("0x{object:x}");
    let args = ["mem", "unity-refs", "--session", "--addr", &at];
    env.dma_fails(&mount, &args, "ManagedObjectUnreadable");
    env.no_local_provider_was_used();
}

#[test]
fn a_managed_watch_opens_its_target_once() {
    let args = [
        "mem",
        "unity-watch",
        "--session",
        "--addr",
        "0x11000",
        "--frames",
        "8",
        "--interval-ms",
        "1",
    ];
    let env = Env::with_bridge("managed");
    env.select_bridge();
    let before = env.requests().matches("hello").count();
    let (exit, value) = env.wb(&args);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["provider"], BRIDGE, "{value}");
    assert_eq!(
        value["result"]["events"],
        json!({"baseline": 1, "changed": 7}),
        "{value}"
    );
    assert_eq!(value["result"]["class_only"], true, "{value}");
    assert_eq!(env.requests().matches("hello").count(), before + 1);

    // A bridge that ends is not an object that disappears, and is not started again.
    let env = Env::with_bridge("managed-exits");
    env.select_bridge();
    let before = env.requests().matches("hello").count();
    let (exit, value) = env.wb(&args);
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    assert!(
        value["code"].as_str().unwrap().starts_with("Bridge"),
        "{value}"
    );
    assert_eq!(env.requests().matches("hello").count(), before + 1);
}

#[test]
fn a_failed_managed_snapshot_keeps_the_one_with_its_tag() {
    let mut object = 0;
    let (env, mount) = Env::with_unity_scene(|memory| object = managed_object(memory));
    let (report, _) = env.unity_snapshot(&mount, "a", object, &["--session"]);
    let file = PathBuf::from(report["path"].as_str().unwrap());
    let first = std::fs::read(&file).unwrap();
    let at = format!("0x{object:x}");
    let args = [
        "mem",
        "unity-snapshot",
        "--session",
        "--tag",
        "a",
        "--addr",
        &at,
    ];

    // The object is freed, its memory goes away, and then the process does.
    write_remote(&mount, object, &[0; 8]);
    env.dma_fails(&mount, &args, "ManagedObjectUnreadable");
    let memory = std::fs::File::options()
        .write(true)
        .open(remote_memory(&mount))
        .unwrap();
    memory.set_len(object).unwrap();
    drop(memory);
    env.dma_fails(&mount, &args, "ManagedObjectUnreadable");
    std::fs::remove_dir_all(mount.join("pid").join(REMOTE_PID.to_string())).unwrap();
    let (exit, value) = env.wb_dma(&mount, &args);
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);

    assert_eq!(std::fs::read(&file).unwrap(), first);
    let files = std::fs::read_dir(file.parent().unwrap()).unwrap();
    assert_eq!(files.count(), 1);
    env.no_local_provider_was_used();
}

/// This process, as if the GameAssembly.dll of a scene in its memory was one of its modules.
struct WithGameAssembly(ProcessRoot, ModuleInfo);

impl MemoryAccess for WithGameAssembly {
    fn info(&self) -> RootInfo {
        self.0.info()
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        self.0.regions()
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        Ok(vec![self.1.clone()])
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        self.0.read(address, len)
    }

    fn write(&self, address: u64, bytes: &[u8]) -> WbResult<()> {
        self.0.write(address, bytes)
    }
}

/// An object with an enum, a static struct and an enum of a class that is not valid. None of their
/// types is the one that the class embeds.
fn indexed_object(memory: &mut UnityMemory) -> u64 {
    const INT: u32 = 0x08 << 16;
    const VALUE: u32 = 0x11 << 16;
    const CLASS: u32 = 0x12 << 16;
    let base = memory.class("System", "Object", 0);
    let value = memory.class("System", "ValueType", base);
    let parent = memory.class("System", "Enum", value);
    let owner = memory.class("Game", "Unit", base);
    let mode = memory.class("Game", "\u{e000}a", parent);
    let spot = memory.class("Game", "Spot", value);
    let bad = memory.class("Game", "Bad", parent);
    let metadata = memory.metadata(600);
    memory.load(&metadata, 0, base, 0x1c << 16);
    memory.load(&metadata, 3, owner, CLASS);
    let [mode_handle, spot_handle, bad_handle] = [(5, mode), (590, spot), (7, bad)]
        .map(|(slot, class)| memory.load(&metadata, slot, class, VALUE));
    memory.pointer(bad + 0x78, 0);
    memory.fields(mode, &[("value__", 0x10, INT, 0)]);
    memory.fields(spot, &[("x", 0x10, INT, 0), ("y", 0x14, INT, 0)]);
    memory.fields(
        owner,
        &[
            ("mode", 0x10, VALUE, mode_handle),
            ("spot", 0, VALUE | 0x10, spot_handle),
            ("bad", 0x14, VALUE, bad_handle),
        ],
    );
    let storage = memory.statics(owner, 0x10);
    memory.put(storage, &[8, 0, 0, 0, 9]);
    let object = memory.instance(owner);
    memory.put(object + 0x10, &[7]);
    // A name is read with what is after it, which the DMA mount has to have.
    memory.allocate(0x200);
    object
}

#[test]
fn value_types_are_found_the_same_in_a_process_and_through_dma() {
    let mut object = 0;
    let (env, mount) = Env::with_unity_scene(|memory| object = indexed_object(memory));
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    assert_eq!(indexed_object(&mut memory), object);

    let at = format!("0x{object:x}");
    let dma = env.dma_ok(
        &mount,
        &["mem", "unity-managed", "--session", "--addr", &at],
    );

    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let (base, size) = memory.game_assembly().unwrap();
    let root = WithGameAssembly(
        ProcessRoot::current().unwrap(),
        ModuleInfo {
            name: "GameAssembly.dll".into(),
            base: base - BASE + moved,
            size,
            path: "C:\\game\\GameAssembly.dll".into(),
        },
    );
    let mut local = inspect_managed_object(&root, object - BASE + moved);
    move_back(&mut local, moved, memory.0.len() as u64);
    std::hint::black_box(&words);

    for key in ["ok", "object", "classes", "fields", "values", "class_index"] {
        assert_eq!(local[key], dma[key], "{key}");
    }
    let fields = &dma["fields"];
    assert_eq!(fields[0]["value"]["value"], 7, "{dma}");
    assert_eq!(fields[1]["value"]["fields"][0]["value"], 8, "{dma}");
    assert_eq!(fields[1]["value"]["fields"][1]["value"], 9, "{dma}");
    assert_eq!(fields[2]["value_state"], "value_type_unresolved", "{dma}");
    let index = &dma["class_index"];
    assert_eq!(index["loaded"], 5, "{dma}");
    assert_eq!(index["errors"][0]["stage"], "managed_class_index_class");
    env.no_local_provider_was_used();
}

/// An object that two static fields lead to: one in an array, and one over another object.
fn rooted_object(memory: &mut UnityMemory) -> u64 {
    const CLASS: u32 = 0x12 << 16;
    const ARRAY: u32 = 0x1d << 16;
    const STATIC: u32 = 0x10;
    let base = memory.class("System", "Object", 0);
    let link = memory.class("Game", "Link", base);
    let roots = memory.class("Game", "Roots", base);
    let metadata = memory.metadata(600);
    memory.load(&metadata, 0, base, 0x1c << 16);
    memory.load(&metadata, 3, link, CLASS);
    memory.load(&metadata, 590, roots, CLASS);
    let element = memory.managed_type(CLASS, 5);
    memory.fields(link, &[("next", 0x10, CLASS, 5)]);
    let fields = [
        ("first", 0, CLASS | STATIC, 5),
        ("all", 8, ARRAY | STATIC, element),
    ];
    memory.fields(roots, &fields);
    let storage = memory.statics(roots, 0x10);
    let [object, first] = [0; 2].map(|_| memory.instance(link));
    let array_class = memory.class("Game", "Link[]", base);
    memory.own_type(array_class, ARRAY, element);
    let array = memory.instance(array_class);
    for (address, value) in [
        (storage, first),
        (storage + 8, array),
        (first + 0x10, object),
        (array + 0x18, 2),
        (array + 0x28, object),
    ] {
        memory.pointer(address, value);
    }
    memory.allocate(0x200);
    object
}

#[test]
fn static_paths_are_the_same_from_a_process_and_through_dma() {
    let mut object = 0;
    let (env, mount) = Env::with_unity_scene(|memory| object = rooted_object(memory));
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    assert_eq!(rooted_object(&mut memory), object);
    let at = format!("0x{object:x}");
    let args = ["mem", "unity-paths", "--session", "--addr", &at];
    let dma = env.dma_ok(&mount, &args);
    assert_eq!(dma["provider"], "dma", "{dma}");
    assert_eq!(dma["warning"], Value::Null, "{dma}");
    let result = &dma["result"];
    assert_eq!(result["depth"], 2, "{dma}");
    assert_eq!(result["complete"], true, "{dma}");
    let paths = result["paths"].as_array().unwrap();
    let labels: Vec<_> = paths.iter().map(|path| &path["label"]).collect();
    assert_eq!(labels, ["Game.Roots.all[1]", "Game.Roots.first -> next"]);
    assert_eq!(paths[0]["provenance"], "managed_static", "{dma}");

    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let (base, size) = memory.game_assembly().unwrap();
    let root = WithGameAssembly(
        ProcessRoot::current().unwrap(),
        ModuleInfo {
            name: "GameAssembly.dll".into(),
            base: base - BASE + moved,
            size,
            path: "C:\\game\\GameAssembly.dll".into(),
        },
    );
    let local = managed_paths(&root, object - BASE + moved, 2).unwrap();
    let mut local = serde_json::to_value(local).unwrap();
    move_back(&mut local, moved, memory.0.len() as u64);
    std::hint::black_box(&words);
    assert_eq!(local, *result);

    // Only the path over the object without a class is gone. Then there is no metadata.
    let roots = memory.word(metadata_slot(&memory, 590));
    let first = memory.word(memory.word(roots + 0xb8));
    write_remote(&mount, first, &[0; 8]);
    let partial = env.dma_ok(&mount, &args);
    assert_eq!(partial["result"]["paths"], json!([paths[0]]), "{partial}");
    assert_eq!(partial["result"]["terminal"], 1, "{partial}");
    assert!(partial["warning"].is_string(), "{partial}");
    write_remote(&mount, base + 0x1800, &[0; 8]);
    env.dma_fails(&mount, &args, "ManagedClassesUnavailable");
    env.no_local_provider_was_used();
}

/// The address of a slot in the table of classes.
fn metadata_slot(memory: &UnityMemory, slot: u64) -> u64 {
    let (module, _) = memory.game_assembly().unwrap();
    memory.word(module + 0x1808) + slot * 8
}

#[test]
fn game_object_types_read_the_same_from_a_process_and_through_dma() {
    let (env, mount) = Env::with_unity_scene(UnityMemory::classless_component);
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    memory.classless_component();
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let local_env = Env::new();
    let pid = pid();
    let mut reports = Vec::new();
    for (command, flag, address) in [
        ("unity-gameobjects", "--gom", GOM),
        ("unity-gameobject", "--addr", ENTRY_OBJECT),
    ] {
        let at = format!("0x{address:x}");
        let dma = env.dma_ok(&mount, &["mem", command, "--session", flag, &at]);
        let at = format!("0x{:x}", address - BASE + moved);
        let args = [
            "mem", command, "--pid", &pid, "--root", "process", flag, &at,
        ];
        let mut local = local_env.dma_ok(&mount, &args);
        move_back(&mut local, moved, memory.0.len() as u64);
        assert_eq!(dma["ok"], true, "{dma}");
        assert_eq!(local["components"], dma["components"]);
        assert_eq!(local["objects"], dma["objects"]);
        for name in ["layer", "tag", "active_self"] {
            assert_eq!(local[name], dma[name]);
        }
        reports.push(dma);
    }
    std::hint::black_box(&words);

    let components = &reports[1]["components"];
    assert_eq!(reports[0]["objects"][0]["components"], *components);
    for (name, value) in [
        ("layer", json!(5)),
        ("tag", json!(20001)),
        ("active_self", json!(true)),
    ] {
        assert_eq!(reports[0]["objects"][0][name], value);
        assert_eq!(reports[1][name], value);
    }
    assert_eq!(components.as_array().unwrap().len(), 2, "{components}");
    assert!(components[0]["managed"].is_string(), "{components}");
    assert!(components[0].get("managed_type").is_none(), "{components}");
    let error = &components[0]["managed_type_error"];
    assert_eq!(error["stage"], "managed_class", "{components}");
    assert_eq!(error["error"]["code"], "InvalidManagedClass");
    assert_eq!(
        components[1]["managed_type"],
        json!({"name": "EntryBehaviour", "namespace": "Sample.Runtime"}),
        "{components}"
    );
    env.no_local_provider_was_used();
}

#[test]
fn component_states_read_the_same_from_a_process_and_through_dma() {
    let change = |memory: &mut UnityMemory| {
        memory.classless_component();
        memory.behaviours();
    };
    let (env, mount) = Env::with_unity_scene(change);
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    change(&mut memory);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let local_env = Env::new();
    let pid = pid();
    let mut reports = Vec::new();
    for (command, flag, address) in [
        ("unity-gameobjects", "--gom", GOM),
        ("unity-gameobject", "--addr", ENTRY_OBJECT),
    ] {
        let at = format!("0x{address:x}");
        let dma = env.dma_ok(&mount, &["mem", command, "--session", flag, &at]);
        let at = format!("0x{:x}", address - BASE + moved);
        let args = [
            "mem", command, "--pid", &pid, "--root", "process", flag, &at,
        ];
        let mut local = local_env.dma_ok(&mount, &args);
        move_back(&mut local, moved, memory.0.len() as u64);
        for name in ["objects", "instance_id", "components"] {
            assert_eq!(local.get(name), dma.get(name), "{name}");
        }
        reports.push(dma);
    }
    std::hint::black_box(&words);

    let (listed, single) = (&reports[0]["objects"][0], &reports[1]);
    assert_eq!(single["instance_id"], -70000, "{single}");
    for name in ["instance_id", "components"] {
        assert_eq!(listed[name], single[name], "{name}");
    }
    let of_each = |name: &str| -> Vec<Value> {
        let components = single["components"].as_array().unwrap();
        components.iter().map(|one| one[name].clone()).collect()
    };
    assert_eq!(
        json!(of_each("instance_id")),
        json!([0, 4242, -12, i32::MAX, i32::MIN])
    );
    assert_eq!(
        json!(of_each("enabled")),
        json!([null, true, false, null, null])
    );
    assert_eq!(of_each("enabled_error")[4]["value"], 7, "{single}");
    env.no_local_provider_was_used();
}

#[test]
fn animator_states_read_the_same_from_a_process_and_through_dma() {
    const STATES: [&str; 12] = [
        "enabled",
        "animator",
        "animator_controller_error",
        "animator_avatar_error",
        "animator_avatar_state_error",
        "animator_human_bones_error",
        "animator_layers_error",
        "animator_parameters_error",
        "animator_clips_error",
        "animator_playables_error",
        "animator_motion_error",
        "animator_schedule_error",
    ];
    animator_states_are_the_same(&STATES, None);
    for error in &STATES[4..] {
        animator_states_are_the_same(&STATES, Some(error));
    }
}

/// `error` is what the first Animator has: its Avatar is of an unknown version of Unity, it has not
/// bound it yet, its controller has no state yet, a parameter of that has an unknown type, Unity does
/// not know a clip that it plays, an input of what plays has no finite weight, or its
/// `applyRootMotion` or its `updateMode` is none that there is.
fn animator_states_are_the_same(states: &[&str], error: Option<&str>) {
    let unsupported = error == Some("animator_avatar_state_error");
    let unbound = error == Some("animator_human_bones_error");
    let unplayed = error == Some("animator_layers_error");
    let unknown = error == Some("animator_parameters_error");
    let missing = error == Some("animator_clips_error");
    let unweighted = error == Some("animator_playables_error");
    let unmoved = error == Some("animator_motion_error");
    let unscheduled = error == Some("animator_schedule_error");
    let change = |memory: &mut UnityMemory| {
        let made = memory.animators();
        if unsupported {
            let check = memory.word(memory.word(made.avatars[0]) + 0x20);
            memory.put(check, &[0xcc]);
        }
        if unbound {
            memory.put(made.natives[0] + 0x1e1, &[0]);
        }
        if unplayed {
            memory.pointer(made.playing[0].playable + 0x128, 0);
        }
        if unknown {
            let entries = made.playing[0].parameters.entries;
            memory.put(entries + 4, &2u32.to_le_bytes());
        }
        if missing {
            // The others play the same clips, but not this one.
            let clip = memory.native_objects(74, &[31337])[0].1;
            memory.allocate(0x200);
            let leaf = made.playing[0].clips[1].states[1].playables[0];
            memory.pointer(leaf + 0x1c0, clip);
        }
        if unweighted {
            let weight = made.playing[0].connected.inputs + 0x28;
            memory.put(weight, &f32::NAN.to_le_bytes());
        }
        if unmoved {
            memory.put(made.natives[0] + 0x472, &[2]);
        }
        if unscheduled {
            memory.put(made.natives[0] + 0x180, &3u32.to_le_bytes());
        }
        // The second has other modes and applies root motion, but its avatar is not set.
        memory.put(made.natives[1] + 0x472, &[1]);
        memory.put(made.natives[1] + 0x17c, &2u32.to_le_bytes());
        memory.put(made.natives[1] + 0x180, &1u32.to_le_bytes());
        let natives = made.natives;
        // The last is destroyed, and one has an avatar that Unity does not know.
        memory.pointer(memory.managed_of(natives[3]) + 0x10, 0);
        let avatar = natives[2] + unity_memory::ANIMATOR_AVATAR;
        memory.put(avatar, &5i32.to_le_bytes());
        natives
    };
    let (env, mount) = Env::with_unity_scene(|memory| {
        change(memory);
    });
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    let natives = change(&mut memory);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let local_env = Env::new();
    let pid = pid();
    let read = |command: &str, flag: &str, address: u64| {
        let at = format!("0x{address:x}");
        let dma = env.dma_ok(&mount, &["mem", command, "--session", flag, &at]);
        let at = format!("0x{:x}", address - BASE + moved);
        let args = [
            "mem", command, "--pid", &pid, "--root", "process", flag, &at,
        ];
        let mut local = local_env.dma_ok(&mount, &args);
        move_back(&mut local, moved, memory.0.len() as u64);
        for name in ["objects", "components"].iter().chain(states) {
            assert_eq!(local.get(name), dma.get(name), "{name}");
        }
        dma
    };
    let listed = read("unity-gameobjects", "--gom", GOM);
    let single = read("unity-gameobject", "--addr", ENTRY_OBJECT);
    assert_eq!(listed["objects"][0]["components"], single["components"]);
    let id = |state: &Value, name: &str| state["animator"][name]["instance_id"].clone();
    for (index, native) in natives.iter().enumerate() {
        let component = &single["components"][index + 1];
        let managed = read("unity-managed", "--addr", memory.managed_of(*native));
        for name in &states[1..] {
            assert_eq!(component.get(name), managed.get(name), "{name}");
        }
        assert_eq!(component["enabled"], true, "{component}");
        let flags = ["avatar_valid", "avatar_human"].map(|name| managed["animator"][name].clone());
        let state_error = &managed["animator_avatar_state_error"]["error"]["code"];
        if index == 0 && unsupported {
            assert_eq!(json!(flags), json!([null, null]), "{managed}");
            assert_eq!(state_error, "UnsupportedUnityAvatar", "{managed}");
        } else {
            let human = (index == 0).then_some(true);
            assert_eq!(json!(flags), json!([human, human]), "{managed}");
            assert_eq!(state_error, &Value::Null, "{managed}");
        }
        let bones = managed["animator"]["human_bones"].as_array();
        let bones_error = &managed["animator_human_bones_error"]["error"]["code"];
        if index == 0 && !unsupported && !unbound {
            let bones = bones.unwrap();
            assert_eq!(bones.len(), unity_memory::HUMAN_BONES, "{managed}");
            let unmapped = bones.iter().filter(|bone| bone["transform"].is_null());
            assert_eq!(unmapped.count(), unity_memory::UNMAPPED_SLOTS.len());
        } else {
            assert_eq!(bones, None, "{managed}");
        }
        let code = (index == 0 && unbound).then_some("UninitializedUnityAnimator");
        assert_eq!(bones_error, &json!(code), "{managed}");
        let motion = &managed["animator"]["root_motion"];
        let wanted = match index {
            0 if unmoved => json!({"has": false}),
            0 if unsupported => json!({"apply": false}),
            0 => json!({"apply": false, "has": false}),
            1 => json!({"apply": true, "has": false}),
            2 => json!({"apply": false}),
            _ => Value::Null,
        };
        assert_eq!(motion, &wanted, "{managed}");
        let code = match index {
            0 if unmoved => json!("InvalidUnityAnimator"),
            0 if unsupported => json!("UnsupportedUnityAvatar"),
            2 => json!("MissingUnityAvatar"),
            _ => Value::Null,
        };
        let motion_error = &managed["animator_motion_error"]["error"]["code"];
        assert_eq!(motion_error, &code, "{managed}");
        let modes = ["update_mode", "culling_mode"].map(|name| &managed["animator"][name]["name"]);
        let wanted = match index {
            0 if unscheduled => json!([null, "AlwaysAnimate"]),
            1 => json!(["AnimatePhysics", "CullCompletely"]),
            3 => json!([null, null]),
            _ => json!(["Normal", "AlwaysAnimate"]),
        };
        assert_eq!(json!(modes), wanted, "{managed}");
        let schedule_error = &managed["animator_schedule_error"]["value"];
        let value = (index == 0 && unscheduled).then_some(3);
        assert_eq!(schedule_error, &json!(value), "{managed}");
        // The last has no native object, which is no error of its layers.
        let plays = index < 3 && !(index == 0 && unplayed);
        let layers = managed["animator"]["layers"].as_array();
        assert_eq!(layers.map(Vec::len), plays.then_some(3), "{managed}");
        for layer in layers.into_iter().flatten() {
            let moves = layer["index"] == 1;
            assert_eq!(layer["in_transition"], moves, "{managed}");
            assert_eq!(layer["next"].is_object(), moves, "{managed}");
            assert!(layer["current"]["name_hash"].is_i64(), "{managed}");
        }
        let code = match index {
            0 if missing => Some("MissingUnityAnimationClip"),
            0 if unplayed => Some("UninitializedUnityAnimator"),
            _ => None,
        };
        let clips_error = &managed["animator_clips_error"]["error"]["code"];
        assert_eq!(clips_error, &json!(code), "{managed}");
        let clips = managed["animator"]["clips"].as_array();
        let clips = clips.map(|all| {
            let clip = |one: &Value| {
                let id = &one["clip"]["instance_id"];
                json!([one["layer"], one["state"], id, one["weight"]])
            };
            all.iter().map(clip).collect::<Vec<_>>()
        });
        let [a, b, c, d] = unity_memory::CLIPS;
        let wanted = json!([
            [0, "current", a, 1.0],
            [1, "current", a, 0.15625],
            [1, "current", b, 0.46875],
            [1, "next", c, 0.375],
            [2, "current", d, 1.0],
        ]);
        let wanted = (index < 3 && code.is_none()).then_some(wanted);
        assert_eq!(json!(clips), json!(wanted), "{managed}");
        let code = (index == 0 && unplayed).then_some("UninitializedUnityAnimator");
        let inputs_code = match index {
            0 if unweighted => Some("InvalidUnityAnimator"),
            _ => code,
        };
        let inputs_error = &managed["animator_playables_error"]["error"]["code"];
        assert_eq!(inputs_error, &json!(inputs_code), "{managed}");
        let inputs = managed["animator"]["playable_inputs"].as_array();
        let inputs = inputs.map(|all| {
            let input = |one: &Value| json!([one["kind"], one["weight"]]);
            all.iter().map(input).collect::<Vec<_>>()
        });
        let wanted = unity_memory::CONNECTED.map(|input| match input {
            Some((kind, weight)) => json!([kind, weight]),
            None => json!([null, null]),
        });
        let wanted = (index < 3 && inputs_code.is_none()).then_some(wanted);
        assert_eq!(json!(inputs), json!(wanted), "{managed}");
        let layers_error = &managed["animator_layers_error"]["error"]["code"];
        assert_eq!(layers_error, &json!(code), "{managed}");
        let code = match index {
            0 if unknown => Some("InvalidUnityAnimator"),
            _ => code,
        };
        let parameters_error = &managed["animator_parameters_error"]["error"]["code"];
        assert_eq!(parameters_error, &json!(code), "{managed}");
        let parameters = managed["animator"]["parameters"].as_array();
        let values = parameters.map(|all| all.iter().map(|one| &one["value"]).collect::<Vec<_>>());
        let wanted = json!([0.5, -7, false, true, -1.25, true, i32::MAX, false]);
        let wanted = (index < 3 && code.is_none()).then_some(wanted);
        assert_eq!(json!(values), json!(wanted), "{managed}");
        let [controller, avatar] = ["controller", "avatar"]
            .map(|part| managed[format!("animator_{part}_error")]["error"]["code"].clone());
        let (ids, codes) = match index {
            0 => (
                json!([unity_memory::CONTROLLER_ID, unity_memory::AVATAR_ID]),
                json!([null, null]),
            ),
            1 => (
                json!([unity_memory::OVERRIDE_ID, null]),
                json!([null, null]),
            ),
            2 => (
                json!([unity_memory::CONTROLLER_ID, null]),
                json!([null, "MissingUnityAvatar"]),
            ),
            _ => (
                json!([null, null]),
                json!(["NullUnityAnimator", "NullUnityAnimator"]),
            ),
        };
        assert_eq!(
            json!([id(&managed, "controller"), id(&managed, "avatar")]),
            ids
        );
        assert_eq!(json!([controller, avatar]), codes, "{managed}");
    }
    env.no_local_provider_was_used();
}

#[test]
fn camera_states_read_the_same_from_a_process_and_through_dma() {
    const STATES: [&str; 6] = [
        "enabled",
        "camera",
        "camera_error",
        "camera_matrix_error",
        "camera_target_error",
        "camera_main_error",
    ];
    let change = |memory: &mut UnityMemory| {
        let natives = memory.cameras();
        // The first renders to a headset, so its outdated projection matrix is not certain, but the one
        // without jitter was set. The second is physical, and has a field of view that is not finite,
        // which its matrix does not need. One is of an unknown version of Unity, and the last is
        // destroyed. All are of a GameObject with the tag MainCamera. The first has a target texture,
        // and that of the second is destroyed.
        memory.put(natives[0] + 0x528, &8u32.to_le_bytes());
        memory.put(natives[0] + 0x545, &[1]);
        memory.put(natives[1] + 0x170, &f32::INFINITY.to_le_bytes());
        memory.put(natives[1] + 0x504, &2u32.to_le_bytes());
        memory.put(ENTRY_OBJECT + 0x44, &5u16.to_le_bytes());
        let texture = unity_memory::CAMERA_TEXTURES[0].1;
        memory.put(natives[0] + 0x33c, &texture.to_le_bytes());
        memory.put(natives[1] + 0x33c, &1i32.to_le_bytes());
        memory.put(natives[1] + 0x3d0, &(-3i32).to_le_bytes());
        let check = memory.word(memory.word(natives[2]) + 0x20);
        memory.put(check, &[0xcc]);
        memory.pointer(memory.managed_of(natives[3]) + 0x10, 0);
        // The first two in Unity's list are disabled and inactive. The third has the first Camera above.
        let objects = memory.objects_global();
        let [disabled, inactive] =
            [700, -700].map(|id| memory.camera_object(natives[0], 0, objects, id, 5));
        memory.put(disabled[1] + 0x28, &[0]);
        memory.put(inactive[0] + 0x46, &[0, 0]);
        memory.put(ENTRY_OBJECT + 0x46, &[1, 1]);
        memory.tagged(&[disabled[0], inactive[0], ENTRY_OBJECT]);
        natives
    };
    let (env, mount) = Env::with_unity_scene(|memory| {
        change(memory);
    });
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    let natives = change(&mut memory);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let local_env = Env::new();
    let pid = pid();
    let read = |command: &str, flag: &str, address: u64| {
        let at = format!("0x{address:x}");
        let dma = env.dma_ok(&mount, &["mem", command, "--session", flag, &at]);
        let at = format!("0x{:x}", address - BASE + moved);
        let args = [
            "mem", command, "--pid", &pid, "--root", "process", flag, &at,
        ];
        let mut local = local_env.dma_ok(&mount, &args);
        move_back(&mut local, moved, memory.0.len() as u64);
        for name in ["objects", "components", "cameras", "camera_count", "main"]
            .iter()
            .chain(&STATES)
        {
            assert_eq!(local.get(name), dma.get(name), "{name}");
        }
        dma
    };
    let listed = read("unity-gameobjects", "--gom", GOM);
    let single = read("unity-gameobject", "--addr", ENTRY_OBJECT);
    assert_eq!(listed["objects"][0]["components"], single["components"]);
    let all = read("unity-cameras", "--gom", GOM);
    assert_eq!(all["ok"], true, "{all}");
    assert_eq!(all["main"]["address"], format!("0x{:x}", natives[0]));
    let found: Vec<_> = all["cameras"].as_array().unwrap().iter().collect();
    let found: Vec<_> = found
        .iter()
        .map(|camera| {
            json!([
                camera["instance_id"],
                camera["enabled"],
                camera["game_object"]["active_in_hierarchy"],
                camera["camera"]["main"],
            ])
        })
        .collect();
    let [first, second, third, fourth] = unity_memory::CAMERA_IDS;
    let active = &single["active_in_hierarchy"];
    assert_eq!(
        json!(found),
        json!([
            [first, true, active, true],
            [fourth, true, active, null],
            [-700, true, false, false],
            [700, false, true, false],
            [second, true, active, false],
            [third, true, active, null],
        ])
    );
    let far = f64::from(1000.0f32);
    let wanted = [
        (json!([far, false]), json!([null, null])),
        (
            json!([far, null]),
            json!(["InvalidUnityCamera", "field_of_view"]),
        ),
        (json!([null, null]), json!(["UnsupportedUnityCamera", null])),
        (json!([null, null]), json!(["NullUnityCamera", null])),
    ];
    for (index, (values, error)) in wanted.iter().enumerate() {
        let component = &single["components"][index + 1];
        let managed = read("unity-managed", "--addr", memory.managed_of(natives[index]));
        for name in &STATES[1..] {
            assert_eq!(component.get(name), managed.get(name), "{name}");
        }
        assert_eq!(component["enabled"], true, "{component}");
        let camera = &managed["camera"];
        let found = json!([camera["far"], camera["field_of_view_effective"]]);
        assert_eq!(found, *values, "{managed}");
        let found = &managed["camera_error"];
        let found = json!([found["error"]["code"], found["property"]]);
        assert_eq!(found, *error, "{managed}");
        let found = &managed["camera_matrix_error"];
        let found = json!([found["error"]["code"], found["property"]]);
        let wanted = match index {
            0 => json!(["UnsupportedUnityCamera", "projection"]),
            _ => json!([null, null]),
        };
        assert_eq!(found, wanted, "{managed}");
        let found = json!([
            camera["target_texture"]["instance_id"],
            camera["target_display"],
            camera["main_camera_tag"],
            managed["camera_target_error"]["error"]["code"],
            managed["camera_target_error"]["property"],
        ]);
        let wanted = match index {
            0 => json!([unity_memory::CAMERA_TEXTURES[0].1, 0, true, null, null]),
            1 => json!([
                null,
                -3,
                true,
                "MissingUnityRenderTexture",
                "target_texture"
            ]),
            _ => json!([null, null, null, null, null]),
        };
        assert_eq!(found, wanted, "{managed}");
        // The view matrix, that of the projection (made from the lens) and the stored one without jitter.
        let names = ["world_to_camera", "projection", "non_jittered_projection"];
        let found = names.map(|name| camera[name][0].as_f64().map(|number| number as f32));
        let wanted = match index {
            0 => [Some(1.0), None, Some(90.0)],
            1 => [Some(1.0), Some(2.7777777), Some(2.7777777)],
            _ => [None; 3],
        };
        assert_eq!(found, wanted, "{managed}");
    }
    env.no_local_provider_was_used();
}

#[test]
fn textures_read_the_same_from_a_process_and_through_dma() {
    let change = |memory: &mut UnityMemory| {
        let good = memory.texture([64, 32, 7], (8, 4));
        let compressed = memory.texture([8, 8, 1], (8, 4));
        memory.put(compressed.native + 0x124, &96i32.to_le_bytes());
        let destroyed = memory.texture([8, 8, 1], (8, 4));
        memory.pointer(destroyed.managed + 0x10, 0);
        [good, compressed, destroyed]
    };
    let (env, mount) = Env::with_unity_scene(|memory| {
        change(memory);
    });
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    let textures = change(&mut memory);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let local_env = Env::new();
    let pid = pid();
    let read = |flag: &str, address: u64, more: &[&str]| {
        let at = format!("0x{address:x}");
        let mut args = vec!["mem", "unity-texture", "--session", flag, &at];
        args.extend(more);
        let dma = env.dma_ok(&mount, &args);
        let at = format!("0x{:x}", address - BASE + moved);
        let mut args = vec!["mem", "unity-texture", "--pid", &pid, "--root", "process"];
        args.extend([flag, &at]);
        args.extend(more);
        let mut local = local_env.dma_ok(&mount, &args);
        move_back(&mut local, moved, memory.0.len() as u64);
        assert_eq!(local, dma);
        dma
    };
    let hex = |range: std::ops::Range<usize>| -> String {
        range
            .map(|at| format!("{:02x}", unity_memory::texture_byte(at)))
            .collect()
    };
    let [good, compressed, destroyed] = textures;
    let full = read("--addr", good.native, &[]);
    assert_eq!(full["ok"], true, "{full}");
    assert_eq!(full["mip"]["raw_hex"], hex(0..8192));
    assert_eq!(read("--managed", good.managed, &[]), full);
    let part = read("--addr", good.native, &["--mip", "1", "--max-bytes", "9"]);
    assert_eq!(part["mip"]["raw_hex"], hex(8192..8201));
    assert_eq!(part["mip"]["size"], 2048);
    assert_eq!(part["mip"]["truncated"], true);
    for (texture, code) in [
        (compressed, "UnsupportedUnityTexture"),
        (destroyed, "NullUnityTexture"),
    ] {
        let report = read("--addr", texture.native, &[]);
        assert_eq!(report["ok"], false);
        assert_eq!(report["error"]["error"]["code"], code, "{report}");
    }
    env.no_local_provider_was_used();
}

#[test]
fn meshes_read_the_same_from_a_process_and_through_dma() {
    let change = |memory: &mut UnityMemory| {
        let interleaved = unity_memory::MeshShape {
            version: 0,
            vertex_count: 300,
            channels: &[(0, [0, 0, 0, 3]), (1, [0, 12, 0, 3])],
            wide: false,
            index_count: 600,
            submeshes: &[[0, 300, 0, 0, 0, 300], [300, 300, 0, 2, 0, 200]],
        };
        let streamed = unity_memory::MeshShape {
            version: 1,
            vertex_count: 5,
            channels: &[(0, [0, 0, 0, 3]), (4, [1, 0, 0, 2])],
            wide: true,
            ..interleaved
        };
        let good = [interleaved, streamed].map(|shape| memory.mesh(&shape));
        let compressed = memory.mesh(&interleaved);
        memory.put(compressed.native + 0x80, &[2]);
        let hidden = memory.mesh(&streamed);
        memory.put(hidden.native + 0x81, &[0]);
        let destroyed = memory.mesh(&interleaved);
        memory.pointer(destroyed.managed + 0x10, 0);
        (good, [compressed, hidden, destroyed])
    };
    let (env, mount) = Env::with_unity_scene(|memory| {
        change(memory);
    });
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    let ([interleaved, streamed], failing) = change(&mut memory);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let local_env = Env::new();
    let pid = pid();
    let read = |flag: &str, address: u64, more: &[&str]| {
        let at = format!("0x{address:x}");
        let mut args = vec!["mem", "unity-mesh", "--session", flag, &at, "--part"];
        args.extend(more);
        let dma = env.dma_ok(&mount, &args);
        let at = format!("0x{:x}", address - BASE + moved);
        let mut args = vec!["mem", "unity-mesh", "--pid", &pid, "--root", "process"];
        args.extend([flag, &at, "--part"]);
        args.extend(more);
        let mut local = local_env.dma_ok(&mount, &args);
        move_back(&mut local, moved, memory.0.len() as u64);
        assert_eq!(local, dma);
        dma
    };
    let hex = |range: std::ops::Range<usize>, byte: fn(usize) -> u8| -> String {
        range.map(|at| format!("{:02x}", byte(at))).collect()
    };
    let (vertex, index) = (unity_memory::texture_byte, unity_memory::index_byte);
    let full = read("--addr", interleaved.native, &["vertices"]);
    assert_eq!(full["ok"], true, "{full}");
    assert_eq!(full["payload"]["raw_hex"], hex(0..7200, vertex));
    let managed = read("--managed", interleaved.managed, &["vertices"]);
    assert_eq!(managed, full);
    let part = ["indices", "--submesh", "1", "--max-bytes", "9"];
    let part = read("--addr", interleaved.native, &part);
    assert_eq!(part["payload"]["raw_hex"], hex(600..609, index));
    assert_eq!(part["payload"]["size"], 600);
    assert_eq!(part["payload"]["truncated"], true);
    let part = read("--addr", streamed.native, &["vertices", "--stream", "1"]);
    assert_eq!(part["payload"]["raw_hex"], hex(64..104, vertex));
    let part = read("--addr", streamed.native, &["indices"]);
    assert_eq!(part["index_format"]["name"], "UInt32");
    assert_eq!(part["payload"]["raw_hex"], hex(0..2400, index));
    let codes = [
        "UnsupportedUnityMesh",
        "UnsupportedUnityMesh",
        "NullUnityMesh",
    ];
    for (mesh, code) in failing.iter().zip(codes) {
        let report = read("--addr", mesh.native, &["indices"]);
        assert_eq!(report["ok"], false);
        assert_eq!(report["error"]["error"]["code"], code, "{report}");
    }
    env.no_local_provider_was_used();
}

#[test]
fn rigidbody_states_read_the_same_from_a_process_and_through_dma() {
    const STATES: [&str; 3] = [
        "rigidbody",
        "rigidbody_config_error",
        "rigidbody_motion_error",
    ];
    let change = |memory: &mut UnityMemory| {
        let natives = memory.rigidbodies();
        // One moves, one has values that are none, one is destroyed, and one has unknown code.
        memory.rigid_dynamic(natives[0], [[1.5, -2.0, 0.25], [0.0, 3.0, -0.5]]);
        let bad = [[f32::NAN, 0.0, 0.0], [0.5, 1.0, 2.0]];
        memory.rigid_dynamic(natives[1], bad);
        memory.put(natives[1] + 0xb0, &0x80i32.to_le_bytes());
        memory.pointer(memory.managed_of(natives[2]) + 0x10, 0);
        let reset = memory.word(memory.word(natives[3]) + 0x28);
        memory.put(reset, &[0xcc]);
        natives
    };
    let (env, mount) = Env::with_unity_scene(|memory| {
        change(memory);
    });
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    let natives = change(&mut memory);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let local_env = Env::new();
    let pid = pid();
    let read = |command: &str, flag: &str, address: u64| {
        let at = format!("0x{address:x}");
        let dma = env.dma_ok(&mount, &["mem", command, "--session", flag, &at]);
        let at = format!("0x{:x}", address - BASE + moved);
        let args = [
            "mem", command, "--pid", &pid, "--root", "process", flag, &at,
        ];
        let mut local = local_env.dma_ok(&mount, &args);
        move_back(&mut local, moved, memory.0.len() as u64);
        for name in ["objects", "components"].iter().chain(&STATES) {
            assert_eq!(local.get(name), dma.get(name), "{name}");
        }
        dma
    };
    let listed = read("unity-gameobjects", "--gom", GOM);
    let single = read("unity-gameobject", "--addr", ENTRY_OBJECT);
    assert_eq!(listed["objects"][0]["components"], single["components"]);
    let invalid = Some("InvalidUnityRigidbody");
    let null = Some("NullUnityRigidbody");
    let errors = [
        [None, None],
        [invalid, invalid],
        [null, null],
        [Some("UnsupportedUnityRigidbody"), None],
    ];
    let reports: Vec<_> = natives
        .iter()
        .zip(errors)
        .enumerate()
        .map(|(index, (native, wanted))| {
            let component = &single["components"][index + 1];
            let managed = read("unity-managed", "--addr", memory.managed_of(*native));
            for name in STATES {
                assert_eq!(component.get(name), managed.get(name), "{name}");
            }
            for (name, code) in STATES[1..].iter().zip(wanted) {
                assert_eq!(managed[name]["error"]["code"], json!(code), "{managed}");
            }
            managed["rigidbody"].clone()
        })
        .collect();
    assert_eq!(reports[0]["linear_velocity"], json!([1.5, -2.0, 0.25]));
    assert_eq!(reports[0]["angular_velocity"], json!([0.0, 3.0, -0.5]));
    assert_eq!(reports[0]["mass"], 1.0);
    assert_eq!(reports[1].get("linear_velocity"), None);
    assert_eq!(reports[1]["angular_velocity"], json!([0.5, 1.0, 2.0]));
    assert_eq!(reports[1].get("constraints"), None);
    assert_eq!(reports[1]["use_gravity"], true);
    assert_eq!(reports[2], Value::Null);
    let zero = json!([0.0, 0.0, 0.0]);
    let still = json!({"linear_velocity": zero, "angular_velocity": zero});
    assert_eq!(reports[3], still);
    env.no_local_provider_was_used();
}

#[test]
fn collider_states_read_the_same_from_a_process_and_through_dma() {
    const STATES: [&str; 4] = [
        "collider",
        "collider_state_error",
        "collider_shape_error",
        "collider_bounds_error",
    ];
    let change = |memory: &mut UnityMemory| {
        let natives = memory.colliders();
        // One is destroyed, some have a shape, and some have a value that is none.
        memory.pointer(memory.managed_of(natives[13]) + 0x10, 0);
        for index in [0, 2, 3, 6, 7] {
            memory.put(natives[index] + 0x30, &[1; 16]);
        }
        memory.put(natives[7] + 0x6c, &f32::NAN.to_le_bytes());
        memory.put(natives[1] + 0x48, &f32::NAN.to_le_bytes());
        memory.put(natives[8] + 0x4c, &[2]);
        // The code of another is not known.
        let getter = memory.word(memory.word(natives[9]) + 0xe8);
        memory.put(getter, &[0xcc]);
        natives
    };
    let (env, mount) = Env::with_unity_scene(|memory| {
        change(memory);
    });
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    let natives = change(&mut memory);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let local_env = Env::new();
    let pid = pid();
    let read = |command: &str, flag: &str, address: u64| {
        let at = format!("0x{address:x}");
        let dma = env.dma_ok(&mount, &["mem", command, "--session", flag, &at]);
        let at = format!("0x{:x}", address - BASE + moved);
        let args = [
            "mem", command, "--pid", &pid, "--root", "process", flag, &at,
        ];
        let mut local = local_env.dma_ok(&mount, &args);
        move_back(&mut local, moved, memory.0.len() as u64);
        for name in ["objects", "components"].iter().chain(&STATES) {
            assert_eq!(local.get(name), dma.get(name), "{name}");
        }
        dma
    };
    let listed = read("unity-gameobjects", "--gom", GOM);
    let single = read("unity-gameobject", "--addr", ENTRY_OBJECT);
    assert_eq!(listed["objects"][0]["components"], single["components"]);
    for (index, native) in natives.iter().enumerate() {
        let component = &single["components"][index + 1];
        let managed = read("unity-managed", "--addr", memory.managed_of(*native));
        for name in STATES {
            assert_eq!(component.get(name), managed.get(name), "{name}");
        }
        let code = |part: &str| managed[format!("collider_{part}_error")]["error"]["code"].clone();
        let wanted = match index {
            1 | 8 => Some("InvalidUnityCollider"),
            13 => Some("NullUnityCollider"),
            _ => None,
        };
        assert_eq!(code("state"), json!(wanted), "{managed}");
        let wanted = match index {
            3 => Some("UncachedUnityColliderBounds"),
            7 => Some("InvalidUnityCollider"),
            9 => Some("UnsupportedUnityCollider"),
            _ => None,
        };
        assert_eq!(code("bounds"), json!(wanted), "{managed}");
        if index == 13 {
            continue;
        }
        let state = &managed["collider"];
        let (.., kind) = unity_memory::COLLIDER_KINDS[index % 7];
        assert_eq!(state["kind"], kind, "{managed}");
        assert_eq!(state["enabled"], index & 1 != 0, "{managed}");
        let trigger = (index != 8).then_some(index & 2 != 0);
        assert_eq!(state["is_trigger"], json!(trigger), "{managed}");
        assert_eq!(state.get("contact_offset").is_some(), index != 1);
        let invalid = (index == 7).then_some("InvalidUnityCollider");
        assert_eq!(code("shape"), json!(invalid), "{managed}");
        let primitive = matches!(kind, "box" | "sphere" | "capsule" | "character_controller");
        assert_eq!(state.get("shape").is_some(), primitive && index != 7);
        // That of the shape, whose center is (0.5, -1, 2), or that of the Transform.
        let center = wanted.is_none().then_some(match index {
            0 | 2 | 6 => [13.0, 22.0, -32.0],
            _ => unity_memory::COLLIDER_POSITION,
        });
        assert_eq!(state["bounds"]["center"], json!(center), "{managed}");
    }
    env.no_local_provider_was_used();
}

#[test]
fn renderer_states_read_the_same_from_a_process_and_through_dma() {
    const STATES: [&str; 7] = [
        "renderer",
        "renderer_error",
        "renderer_bounds_error",
        "renderer_materials_error",
        "renderer_skin_error",
        "renderer_offscreen_error",
        "renderer_mesh_error",
    ];
    let change = |memory: &mut UnityMemory| {
        let natives = memory.renderers();
        // The last is destroyed, one has bounds that are none, and a bone is not known to Unity.
        memory.pointer(memory.managed_of(natives[7]) + 0x10, 0);
        memory.set_bounds(natives[2], [f32::NAN; 6]);
        let bones = [unity_memory::RENDERER_BONES[0], 5];
        let layout = unity_memory::RENDERER_LAYOUTS[1];
        memory.set_bones(natives[4], layout, 0, &bones);
        // Another is skinned too, and its offscreen state is none.
        let class = memory.word(memory.managed_of(natives[4]));
        memory.pointer(memory.managed_of(natives[6]), class);
        memory.skin(natives[6], layout, &[], 0, &[]);
        memory.put(natives[6] + u64::from(layout.offscreen), &[2]);
        // A material of one is not known to Unity either.
        let materials = unity_memory::RENDERER_LAYOUTS[0].materials;
        memory.set_ids(natives[3] + u64::from(materials), &[0, 5]);
        // One that is skinned and one with a MeshFilter have a mesh, and that of another is missing.
        let ids = unity_memory::RENDERER_MATERIALS;
        let mut objects = memory.native_materials(&[ids[0], ids[2]]);
        objects.extend(memory.native_objects(43, &[-7300]));
        let mesh = objects[2].1;
        let first = unity_memory::RENDERER_LAYOUTS[0];
        memory.materials(natives[0], first, &objects, &ids);
        memory.set_mesh(natives[0], first, -7300, mesh);
        memory.materials(natives[5], layout, &objects, &ids);
        memory.mesh_filter(natives[5], layout, -7300);
        memory.set_mesh(natives[4], layout, 7, 0);
        natives
    };
    let (env, mount) = Env::with_unity_scene(|memory| {
        change(memory);
    });
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    let natives = change(&mut memory);
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let local_env = Env::new();
    let pid = pid();
    let read = |command: &str, flag: &str, address: u64| {
        let at = format!("0x{address:x}");
        let dma = env.dma_ok(&mount, &["mem", command, "--session", flag, &at]);
        let at = format!("0x{:x}", address - BASE + moved);
        let args = [
            "mem", command, "--pid", &pid, "--root", "process", flag, &at,
        ];
        let mut local = local_env.dma_ok(&mount, &args);
        move_back(&mut local, moved, memory.0.len() as u64);
        for name in ["objects", "components"].iter().chain(&STATES) {
            assert_eq!(local.get(name), dma.get(name), "{name}");
        }
        dma
    };
    let listed = read("unity-gameobjects", "--gom", GOM);
    let single = read("unity-gameobject", "--addr", ENTRY_OBJECT);
    assert_eq!(listed["objects"][0]["components"], single["components"]);
    for (index, native) in natives.iter().enumerate() {
        let component = &single["components"][index + 1];
        let managed = read("unity-managed", "--addr", memory.managed_of(*native));
        for name in STATES {
            assert_eq!(component.get(name), managed.get(name), "{name}");
        }
        if index == 7 {
            let code = &managed["renderer_error"]["error"]["code"];
            assert_eq!(code, "NullUnityRenderer", "{managed}");
        } else {
            let state = &managed["renderer"];
            assert_eq!(state["enabled"], index & 2 != 0, "{managed}");
            assert_eq!(state["visible"], index & 1 != 0, "{managed}");
            assert_eq!(state.get("bounds").is_some(), index != 2, "{managed}");
            assert_eq!(state.get("skin").is_some(), index % 6 == 0, "{managed}");
            let update = match index {
                0 => json!(false),
                4 => json!(true),
                _ => Value::Null,
            };
            assert_eq!(state["update_when_offscreen"], update, "{managed}");
            let materials: Vec<_> = state["materials"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|material| material["instance_id"].as_i64().unwrap_or(0))
                .collect();
            let wanted = match index {
                3 => vec![],
                _ => unity_memory::RENDERER_MATERIALS.map(i64::from).to_vec(),
            };
            assert_eq!(materials, wanted, "{managed}");
            let code =
                |part: &str| managed[format!("renderer_{part}_error")]["error"]["code"].clone();
            let wanted = (index == 2).then_some("InvalidUnityRenderer");
            assert_eq!(code("bounds"), json!(wanted), "{managed}");
            let wanted = (index == 3).then_some("MissingUnityMaterial");
            assert_eq!(code("materials"), json!(wanted), "{managed}");
            let wanted = (index == 4).then_some("MissingUnityBone");
            assert_eq!(code("skin"), json!(wanted), "{managed}");
            let wanted = (index == 6).then_some("InvalidUnityRenderer");
            assert_eq!(code("offscreen"), json!(wanted), "{managed}");
            let wanted = (index == 4).then_some("MissingUnityMesh");
            assert_eq!(code("mesh"), json!(wanted), "{managed}");
            let mesh = state.get("mesh");
            assert_eq!(mesh.is_some(), [0, 5, 6].contains(&index), "{managed}");
            let id = mesh.and_then(|mesh| mesh["instance_id"].as_i64());
            let wanted = [0, 5].contains(&index).then_some(-7300);
            assert_eq!(id, wanted, "{managed}");
        }
    }
    std::hint::black_box(&words);
    env.no_local_provider_was_used();
}

#[test]
fn hierarchy_states_read_the_same_from_a_process_and_through_dma() {
    let (env, mount) = Env::with_unity_scene(UnityMemory::family);
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    memory.family();
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let local_env = Env::new();
    let pid = pid();
    let read = |command: &str, flag: &str, address: u64| {
        let at = format!("0x{address:x}");
        let dma = env.dma_ok(&mount, &["mem", command, "--session", flag, &at]);
        let at = format!("0x{:x}", address - BASE + moved);
        let args = [
            "mem", command, "--pid", &pid, "--root", "process", flag, &at,
        ];
        let mut local = local_env.dma_ok(&mount, &args);
        move_back(&mut local, moved, memory.0.len() as u64);
        (dma, local)
    };

    let (dma, local) = read("unity-gameobjects", "--gom", GOM);
    assert_eq!(local["objects"], dma["objects"]);
    let objects = dma["objects"].as_array().unwrap();
    let states: Vec<_> = objects
        .iter()
        .map(|object| {
            (
                object["name"].as_str().unwrap(),
                &object["active_in_hierarchy"],
            )
        })
        .collect();
    assert_eq!(
        states,
        [
            ("UnityEntry", &json!(true)),
            ("Root", &json!(true)),
            ("Off", &json!(false)),
            ("Child", &json!(false)),
            ("Stray", &Value::Null),
        ]
    );
    let error = &objects[4]["active_hierarchy_error"];
    assert_eq!(error["stage"], "active_hierarchy", "{error}");
    assert_eq!(error["ancestor"], 1, "{error}");
    assert_eq!(error["active_self"], true, "{error}");

    for object in objects {
        let address = object["object"].as_str().unwrap();
        let address = u64::from_str_radix(&address[2..], 16).unwrap();
        let (dma, local) = read("unity-gameobject", "--addr", address);
        for name in [
            "components",
            "active_self",
            "active_in_hierarchy",
            "active_hierarchy_error",
        ] {
            assert_eq!(local.get(name), dma.get(name), "{name}");
            assert_eq!(object.get(name), dma.get(name), "{name}");
        }
    }
    std::hint::black_box(&words);
    env.no_local_provider_was_used();
}

#[test]
fn scenes_read_the_same_from_a_process_and_through_dma() {
    for (offset, bad_name) in [(0x88, false), (0xa0, false), (0x88, true)] {
        let change = |memory: &mut UnityMemory| {
            memory.family();
            let scene = memory.family_scene(offset);
            if bad_name {
                memory.put(scene + 0x38 + 0x1f, &[0x3f]);
            }
        };
        let (env, mount) = Env::with_unity_scene(change);
        let mut memory = UnityMemory::new();
        memory.hierarchy();
        memory.scene();
        change(&mut memory);
        let words = local_scene(&memory);
        let moved = words.as_ptr() as u64;
        let local_env = Env::new();
        let pid = pid();
        let child = memory.listed()[3];
        let mut reports = Vec::new();
        for (command, flag, address) in [
            ("unity-gameobjects", "--gom", GOM),
            ("unity-gameobject", "--addr", child),
        ] {
            let at = format!("0x{address:x}");
            let dma = env.dma_ok(&mount, &["mem", command, "--session", flag, &at]);
            let at = format!("0x{:x}", address - BASE + moved);
            let args = [
                "mem", command, "--pid", &pid, "--root", "process", flag, &at,
            ];
            let mut local = local_env.dma_ok(&mount, &args);
            move_back(&mut local, moved, memory.0.len() as u64);
            for name in ["objects", "scene", "scene_error"] {
                assert_eq!(local.get(name), dma.get(name), "{name}");
            }
            reports.push(dma);
        }
        std::hint::black_box(&words);

        let scene = &reports[1]["scene"];
        let error = &reports[1]["scene_error"];
        for object in reports[0]["objects"].as_array().unwrap() {
            assert_eq!(&object["scene"], scene);
            assert_eq!(&object["scene_error"], error);
        }
        let found = if bad_name {
            assert!(scene.is_null(), "{scene}");
            assert_eq!(error["stage"], "scene_name", "{error}");
            error
        } else {
            assert!(error.is_null(), "{error}");
            assert_eq!(scene["name"], "B\u{e4}ttle", "{scene}");
            scene
        };
        assert_eq!(found["handle"], -1234, "{found}");
        assert_eq!(found["path"], FAMILY_SCENE_PATH, "{found}");
        assert_eq!(found["loaded"], true, "{found}");
        env.no_local_provider_was_used();
    }
}

#[test]
fn a_game_object_batch_reads_the_same_from_a_process_and_through_dma() {
    let (env, mount) = Env::with_unity_scene(UnityMemory::classless_component);
    let file = env.dir.path().join("ops.json");
    let file = file.to_str().unwrap();
    let run = |env: &Env, moved: u64, target: &[&str]| {
        let (gom, object) = (GOM - BASE + moved, ENTRY_OBJECT - BASE + moved);
        let ops = json!([
            {"id": "all", "op": "unity_gameobjects", "gom": gom, "lists": ["0x18"], "name": "Entry"},
            {"id": "go", "op": "unity_gameobject", "addr": "$all.objects[0].object"},
            {"op": "unity_gameobject", "addr": object},
            {"op": "unity_gameobject", "addr": "$all.objects[*].object", "select": ["name", "layer", "tag", "active_self", "components[1].managed_type"]},
            {"op": "unity_managed", "addr": "$go.components[*].managed", "select": ["object", "type.name"]},
        ]);
        std::fs::write(file, ops.to_string()).unwrap();
        let args = [&["mem", "batch", "--batch-file", file], target].concat();
        let report = env.dma_ok(&mount, &args);
        assert_eq!(report["succeeded"], 5, "{report}");
        report
    };
    let dma = run(&env, BASE, &["--session"]);

    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    memory.classless_component();
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let target = ["--pid", &pid(), "--root", "process"];
    let mut local = run(&Env::new(), moved, &target);
    move_back(&mut local, moved, memory.0.len() as u64);
    std::hint::black_box(&words);

    assert_eq!(dma["root"]["kind"], "dma", "{dma}");
    assert_eq!(local["root"]["kind"], "process", "{local}");
    let results = &dma["results"];
    for index in 0..5 {
        assert_eq!(local["results"][index]["value"], results[index]["value"]);
    }
    let (gom, object) = (format!("0x{GOM:x}"), format!("0x{ENTRY_OBJECT:x}"));
    for (index, args) in [
        (
            0,
            &[
                "mem",
                "unity-gameobjects",
                "--session",
                "--gom",
                &gom,
                "--list",
                "0x18",
                "--name",
                "Entry",
            ][..],
        ),
        (
            1,
            &["mem", "unity-gameobject", "--session", "--addr", &object],
        ),
        (
            2,
            &["mem", "unity-gameobject", "--session", "--addr", &object],
        ),
    ] {
        assert_eq!(results[index]["value"], env.dma_ok(&mount, args));
    }
    let picked = &results[3]["value"]["items"][0]["value"];
    for name in ["layer", "tag", "active_self"] {
        assert!(!picked[name].is_null(), "{picked}");
        assert_eq!(picked[name], results[1]["value"][name]);
    }
    let items = &results[4]["value"]["items"];
    assert!(items[0]["value"]["object"].is_string(), "{items}");
    assert_eq!(items[0]["missing"][0]["path"], "type.name", "{items}");
    assert_eq!(items[1]["value"]["type.name"], "EntryBehaviour", "{items}");
    env.no_local_provider_was_used();
}

#[test]
fn a_unity_object_reads_the_same_from_a_process_and_through_dma() {
    let (env, mount) = Env::with_unity_target();
    let file = env.dir.path().join("ops.json");
    let file = file.to_str().unwrap();
    let run = |env: &Env, slot: u64, target: &[&str]| {
        let ops = json!([
            {"id": "slot", "op": "read", "addr": slot, "type": "ptr"},
            {"op": "unity_object", "addr": "$slot.value"},
        ]);
        std::fs::write(file, ops.to_string()).unwrap();
        let args = [&["mem", "batch", "--batch-file", file], target].concat();
        let report = env.dma_ok(&mount, &args);
        assert_eq!(report["succeeded"], 2, "{report}");
        report
    };
    // Where the view dictionary has its second view.
    let slot = unity_memory::ENTRIES + 0x48;
    let dma = run(&env, slot, &["--session"]);

    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    let words = local_scene(&memory);
    let moved = words.as_ptr() as u64;
    let local = run(
        &Env::new(),
        slot - BASE + moved,
        &["--pid", &pid(), "--root", "process"],
    );
    std::hint::black_box(&words);

    assert_eq!(dma["root"]["kind"], "dma", "{dma}");
    assert_eq!(local["root"]["kind"], "process", "{local}");
    // Only the addresses differ.
    let mut found = local["results"][1]["value"].clone();
    move_back(&mut found, moved, memory.0.len() as u64);
    assert_eq!(found["hierarchy"]["ok"], true, "{local}");
    assert_eq!(found, dma["results"][1]["value"]);
}

#[test]
fn a_scene_is_not_read_through_a_bridge_that_cannot_read() {
    let env = Env::with_bridge("service-only");
    let last = env.scene_fails(7, "ReadFailed");
    assert_eq!(last, attempt(BRIDGE, "read", "failed"));
    let value = env.status();
    assert_eq!(value["providers"][0]["status"], "unprobed");
    assert_eq!(value["providers"][1]["status"], "failed");
}
