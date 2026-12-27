use makingrest_control::{
    Action, CaptureTarget, Desktop, FakeDesktop, FakeWindow, Monitor, MouseButton, Rect, TreeLimits,
};
use makingrest_remote::crypto::TlsIdentity;
use makingrest_remote::protocol::*;
use makingrest_remote::server::{AgentServer, AgentServerConfig, BindMode};
use makingrest_remote::{RemoteDesktop, client, framing, transport};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct Fixture {
    server: AgentServer,
    probe: FakeDesktop,
    endpoint: String,
    staging: PathBuf,
    auto_confirm: bool,
    agent_confirmed: bool,
    observed_code: Option<String>,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn start(auto_confirm: bool, agent_version: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        unsafe {
            std::env::set_var("MAKINGREST_HOME", &home);
        }
        let desktop = FakeDesktop::new(vec![
            FakeWindow::new(10, "Fixture Game", Rect::new(0, 0, 800, 600)),
            FakeWindow::new(11, "Fixture Overlay", Rect::new(40, 40, 320, 180)),
        ]);
        desktop.set_monitors(vec![Monitor {
            index: 0,
            name: "FAKE1".into(),
            friendly_name: "Fake monitor".into(),
            id: "fake-1".into(),
            bounds: Rect::new(0, 0, 1600, 1000),
            work_area: Rect::new(0, 0, 1600, 1000),
            scale: 1.0,
            primary: true,
        }]);
        let probe = desktop.clone();
        let staging = dir.path().join("staging");
        let identity = TlsIdentity::generate("makingrest-agent").unwrap();
        let config = AgentServerConfig {
            bind: BindMode::Loopback,
            port: 0,
            auto_confirm,
            staging_root: staging.clone(),
            pairing_path: dir.path().join("agent").join("pairing.json"),
            log_path: dir.path().join("agent").join("agent.log"),
            agent_version: agent_version.into(),
            identity,
            pair_timeout_ms: 120_000,
        };
        let (server, addr) = AgentServer::bind(config, Box::new(desktop)).unwrap();
        let endpoint = format!("127.0.0.1:{}", addr.port());
        Self {
            server,
            probe,
            endpoint,
            staging,
            auto_confirm,
            agent_confirmed: false,
            observed_code: None,
            _dir: dir,
        }
    }

    /// `drive` with nobody on the agent side to press Confirm.
    fn drive_unconfirmed<F, T>(&mut self, client: F) -> (T, Option<String>)
    where
        F: FnOnce(String) -> Result<T, String> + Send + 'static,
        T: Send + 'static,
    {
        self.agent_confirmed = true; // `drive` confirms once
        self.drive(client)
    }

    /// Runs `client` on a thread while this thread serves connections. The agent-side
    /// Confirm is pressed as soon as the code is displayed (the normal installer action).
    fn drive<F, T>(&mut self, client: F) -> (T, Option<String>)
    where
        F: FnOnce(String) -> Result<T, String> + Send + 'static,
        T: Send + 'static,
    {
        let endpoint = self.endpoint.clone();
        let done = Arc::new(AtomicBool::new(false));
        let done_in = done.clone();
        let handle = std::thread::spawn(move || {
            struct Guard(Arc<AtomicBool>);
            impl Drop for Guard {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }
            let _guard = Guard(done_in);
            client(endpoint)
        });
        loop {
            self.server.poll_once().unwrap();
            if let Some(code) = self.server.pairing_code() {
                if self.observed_code.is_none() {
                    self.observed_code = Some(code.to_string());
                }
                if !self.auto_confirm && !self.agent_confirmed {
                    self.server.confirm_agent().unwrap();
                    self.agent_confirmed = true;
                }
            }
            if done.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let out = handle.join().expect("client thread panicked");
        match out {
            Ok(value) => (value, self.observed_code.clone()),
            Err(e) => panic!("client failed: {e}"),
        }
    }
}

#[test]
fn pairing_code_matches_on_both_sides_and_desktop_conformance_passes() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(false, env!("CARGO_PKG_VERSION"));
    let staged = fixture.staging.clone();
    let (report, server_code) = fixture.drive(move |endpoint| {
        let attempt = client::pair_begin(&endpoint).map_err(|e| e.to_string())?;
        let code = attempt.code.clone();
        assert_eq!(attempt.challenge.protocol, PROTOCOL);
        attempt
            .wait_until_paired(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        let pairing = attempt.save().map_err(|e| e.to_string())?;
        let device_id = pairing.device_id.clone();
        let desktop = RemoteDesktop::connect(&endpoint, pairing).map_err(|e| e.to_string())?;

        let mut d = desktop;
        assert_eq!(d.backend(), "remote");
        let monitors = d.monitors().map_err(|e| e.to_string())?;
        assert_eq!(monitors.len(), 1);
        assert_eq!(monitors[0].name, "FAKE1");
        let windows = d.windows().map_err(|e| e.to_string())?;
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].title, "Fixture Game");
        assert_eq!(d.window_at(100, 100).unwrap(), Some(10));
        assert_eq!(d.window_at_input(100, 100).unwrap(), Some(10));
        assert!(!d.window_passes_input(10).unwrap());
        assert_eq!(d.foreground().unwrap(), Some(10));

        // Captures round-trip through PNG.
        let capture = d
            .capture(&CaptureTarget::Window(10))
            .map_err(|e| e.to_string())?;
        assert_eq!(capture.area.width, 800);
        assert_eq!(capture.frame.width, 800);
        assert_eq!(capture.method, "fake");
        let lines = d.read_text(&capture.frame).map_err(|e| e.to_string())?;
        assert!(lines.is_empty());

        // Input needs approval on the agent side.
        let refused = d.focus(10).unwrap_err();
        assert!(
            matches!(refused, makingrest_control::ControlError::Refused(_)),
            "{refused:?}"
        );
        d.approve_window(10).map_err(|e| e.to_string())?;
        d.focus(10).map_err(|e| e.to_string())?;
        d.perform(&Action::Click {
            x: 100,
            y: 100,
            button: MouseButton::Left,
            count: 1,
        })
        .map_err(|e| e.to_string())?;
        d.perform(&Action::TypeText {
            text: "hello world".into(),
        })
        .map_err(|e| e.to_string())?;
        // Input outside the approved window is refused.
        let outside = d
            .perform(&Action::Click {
                x: 1000,
                y: 900,
                button: MouseButton::Left,
                count: 1,
            })
            .unwrap_err();
        assert!(matches!(
            outside,
            makingrest_control::ControlError::Refused(_)
        ));
        // A window other than the approved one cannot be focused or closed.
        let other = d.focus(11).unwrap_err();
        assert!(matches!(
            other,
            makingrest_control::ControlError::Refused(_)
        ));
        let tree = d
            .ui_tree(10, TreeLimits::default())
            .map_err(|e| e.to_string())?;
        assert!(tree.count() > 0);
        assert!(!d.locked());
        match d.identify(Duration::from_millis(200)) {
            Ok(()) => {}
            Err(makingrest_control::ControlError::Unsupported(_)) => {}
            Err(e) => return Err(format!("identify failed: {e}")),
        }

        // Stage and launch a small program (the agent exe with --version).
        let agent_exe = std::fs::read(env!("CARGO_BIN_EXE_makingrest-agent")).unwrap();
        d.stage_files(&[
            ("run-1/hello.txt".into(), b"hello staged".to_vec()),
            ("run-1/empty.bin".into(), Vec::new()),
            ("run-1/agent.exe".into(), agent_exe),
        ])
        .map_err(|e| e.to_string())?;
        let pid = d
            .launch("run-1/agent.exe", &["--version".into()], None)
            .map_err(|e| e.to_string())?;
        assert!(pid > 0);
        // Killing a pid the agent did not launch is a typed refusal.
        let kill_err = d.kill(999_999).unwrap_err();
        assert_eq!(kill_err.code, "NotLaunchedByAgent");

        Ok::<_, String>((code, device_id))
    });
    assert_eq!(server_code.as_deref(), Some(report.0.as_str()));
    assert_eq!(fixture.probe.text_of(10), "hello world");
    let actions = fixture.probe.actions();
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, Action::TypeText { text } if text == "hello world"))
    );
    assert_eq!(
        std::fs::read(staged.join("run-1").join("hello.txt")).unwrap(),
        b"hello staged"
    );
    assert!(staged.join("run-1").join("empty.bin").exists());
    assert!(fixture.server.is_paired());
    assert!(fixture.server.pairing_state().paired_info().is_some());
    let _ = report.1;
}

#[test]
fn every_remote_capture_is_a_new_look_at_the_screen() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(false, env!("CARGO_PKG_VERSION"));
    // The agent's desktop would answer from its last frame for as long as this test runs,
    // while the window goes on changing.
    fixture.probe.keep_frames(Duration::from_secs(600));
    fixture.probe.set_animating(true);
    let ((first, second), _) = fixture.drive(|endpoint| {
        let attempt = client::pair_begin(&endpoint).map_err(|e| e.to_string())?;
        attempt
            .wait_until_paired(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        let pairing = attempt.save().map_err(|e| e.to_string())?;
        let mut d = RemoteDesktop::connect(&endpoint, pairing).map_err(|e| e.to_string())?;
        let window = CaptureTarget::Window(10);
        // What a settle poll does: two looks in a row, compared by their hash.
        let first = d.capture_fresh(&window).map_err(|e| e.to_string())?;
        let second = d.capture_fresh(&window).map_err(|e| e.to_string())?;
        Ok::<_, String>((first.frame.screen_hash(), second.frame.screen_hash()))
    });
    assert_ne!(first, second, "the second look got the first one's frame");
    assert_eq!(fixture.probe.captures(), 2);
}

#[test]
fn tls_smoke_handshake() {
    let server_identity = TlsIdentity::generate("server").unwrap();
    let server_fp = server_identity.fingerprint.clone();
    let client_identity = TlsIdentity::generate("client").unwrap();
    let client_fp = client_identity.fingerprint.clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server_thread = std::thread::spawn(move || {
        let (sock, _) = listener.accept().unwrap();
        let (stream, peer) =
            transport::accept(sock, &server_identity, Duration::from_secs(5)).unwrap();
        drop(stream);
        peer
    });
    let (stream, peer) = transport::connect(
        &format!("127.0.0.1:{}", addr.port()),
        &client_identity,
        Duration::from_secs(5),
    )
    .unwrap();
    drop(stream);
    let server_peer = server_thread.join().unwrap();
    assert_eq!(peer.fingerprint, server_fp);
    assert_eq!(server_peer.fingerprint, client_fp);
}

#[test]
fn unpaired_requests_are_refused_with_typed_codes() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(true, env!("CARGO_PKG_VERSION"));
    let (result, _) = fixture.drive(move |endpoint| {
        // Build a TLS connection without pairing and send Focus straight away.
        let identity = TlsIdentity::generate("harness").map_err(|e| e.to_string())?;
        let (mut stream, _peer) = transport::connect(&endpoint, &identity, Duration::from_secs(3))
            .map_err(|e| e.to_string())?;
        let hello = Hello {
            protocol: PROTOCOL,
            version: env!("CARGO_PKG_VERSION").into(),
            role: "harness".into(),
            device_id: None,
            cert_fp: identity.fingerprint.clone(),
            capabilities: vec![],
        };
        framing::write_json(&mut stream, framing::KIND_HELLO, &hello).map_err(|e| e.to_string())?;
        let _server_hello: Hello = framing::read_json(&mut stream, Some(framing::KIND_HELLO))
            .map_err(|e| e.to_string())?;
        let req = Request {
            id: 7,
            device_id: None,
            op: Op::Focus { window: 10 },
        };
        framing::write_json(&mut stream, framing::KIND_REQUEST, &req).map_err(|e| e.to_string())?;
        let response: Response = framing::read_json(&mut stream, Some(framing::KIND_RESPONSE))
            .map_err(|e| e.to_string())?;
        let err = response.into_result().unwrap_err();
        assert_eq!(err.code, "AgentUnpaired");
        assert!(!err.fix.is_empty());
        drop(stream);

        // Protocol mismatch is reported in the request path as a typed error.
        let identity = TlsIdentity::generate("harness").map_err(|e| e.to_string())?;
        let (mut stream, _) = transport::connect(&endpoint, &identity, Duration::from_secs(3))
            .map_err(|e| e.to_string())?;
        let hello = Hello {
            protocol: 99,
            version: env!("CARGO_PKG_VERSION").into(),
            role: "harness".into(),
            device_id: None,
            cert_fp: identity.fingerprint.clone(),
            capabilities: vec![],
        };
        framing::write_json(&mut stream, framing::KIND_HELLO, &hello).map_err(|e| e.to_string())?;
        let _: Hello = framing::read_json(&mut stream, Some(framing::KIND_HELLO))
            .map_err(|e| e.to_string())?;
        framing::write_json(&mut stream, framing::KIND_REQUEST, &req).map_err(|e| e.to_string())?;
        let response: Response = framing::read_json(&mut stream, Some(framing::KIND_RESPONSE))
            .map_err(|e| e.to_string())?;
        drop(stream);
        assert_eq!(
            response.into_result().unwrap_err().code,
            "AgentProtocolMismatch"
        );
        Ok::<_, String>(())
    });
    let () = result;
}

#[test]
fn a_stale_agent_version_and_wrong_pin_are_typed() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(true, "0.0.1");
    let (result, _) = fixture.drive(move |endpoint| {
        let attempt = client::pair_begin(&endpoint).map_err(|e| e.to_string())?;
        attempt
            .wait_until_paired(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        let mut pairing = attempt.save().map_err(|e| e.to_string())?;
        // Probe detects the stale version with a fix naming the payload path.
        let err = makingrest_target_stale_check(&attempt).unwrap_err();
        assert_eq!(err.code, "AgentStale");
        assert!(err.message.contains("0.0.1"));
        assert!(err.fix.contains("payload\\bin\\makingrest-agent.exe"));

        // A changed server fingerprint is a typed pin mismatch.
        pairing.server_fingerprint = "00".repeat(32);
        let err = RemoteDesktop::connect(&endpoint, pairing).err().unwrap();
        assert_eq!(err.code, "AgentTlsPinMismatch");
        Ok::<_, String>(())
    });
    let () = result;
}

/// Uses the Hello returned by a pinned probe to check stale version detection without
/// depending on the target crate (which would be a test cycle).
fn makingrest_target_stale_check(
    attempt: &client::PairingAttempt,
) -> Result<(), makingrest_wbcore::TypedFailure> {
    let hello = attempt.probe_hello()?;
    if hello.version != env!("CARGO_PKG_VERSION") {
        return Err(makingrest_wbcore::TypedFailure::new(
            "AgentStale",
            format!(
                "agent version {} does not match this harness {}",
                hello.version,
                env!("CARGO_PKG_VERSION")
            ),
            format!(
                "Copy payload\\bin\\makingrest-agent.exe from MakingRest {} on the harness PC to the game PC and run it; pairing is kept when the protocol is unchanged.",
                env!("CARGO_PKG_VERSION")
            ),
        ));
    }
    Ok(())
}

#[test]
fn the_agent_binary_serves_over_loopback_and_pairs() {
    let _env = ENV_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    unsafe {
        std::env::set_var("MAKINGREST_HOME", &home);
    }
    let pairing_path = dir.path().join("agent").join("pairing.json");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_makingrest-agent"))
        .args([
            "--serve",
            "--desktop",
            "fake",
            "--bind",
            "loopback",
            "--port",
            "0",
            "--print-addr",
            "--yes",
            "--pairing",
            pairing_path.to_str().unwrap(),
            "--localappdata",
            dir.path().join("local").to_str().unwrap(),
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = std::io::BufReader::new(stdout);
    let mut line = String::new();
    use std::io::BufRead;
    reader.read_line(&mut line).unwrap();
    let endpoint = line
        .trim()
        .strip_prefix("LISTENING ")
        .expect("agent printed LISTENING")
        .to_string();

    let (pairing, _code) = client::pair_now(&endpoint).expect("pair with the agent binary");
    let mut desktop = RemoteDesktop::connect(&endpoint, pairing).expect("connect after pairing");
    let windows = desktop.windows().expect("agent served windows");
    assert!(windows.iter().any(|w| w.title == "Fixture Game"));
    assert!(std::path::Path::new(&pairing_path).exists());
    let _ = child.kill();
    let _ = child.wait();
}

/// The state of the agent at `endpoint`, which must be waiting to be paired.
fn waiting(endpoint: &str) -> Result<client::UnpairedAgent, String> {
    match client::agent_state(Some(endpoint)).map_err(|e| e.to_string())? {
        client::AgentState::AwaitingPairing(agent) => Ok(agent),
        other => Err(format!("not waiting to be paired: {other:?}")),
    }
}

#[test]
fn a_listening_unpaired_agent_is_reported_and_its_code_can_be_shown_again() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(true, "9.9.9");
    let (first, _) = fixture.drive(|endpoint| waiting(&endpoint));
    assert_eq!(first.endpoint, fixture.endpoint);
    assert_eq!(first.agent_version, "9.9.9");
    assert!(!first.identity_changed);
    // Looking never starts pairing.
    assert_eq!(fixture.server.pairing_code(), None);

    let (attempt, _) =
        fixture.drive(|endpoint| client::pair_begin(&endpoint).map_err(|e| e.to_string()));
    let (again, _) = fixture.drive(|endpoint| waiting(&endpoint));
    assert_eq!(attempt.live_code(&again), Some(attempt.code.as_str()));
    assert_eq!(fixture.server.pairing_code(), Some(attempt.code.clone()));
    // An agent that restarted has a new certificate, so the old code is not offered for it.
    let restarted = client::UnpairedAgent {
        server_fingerprint: "other".into(),
        ..again
    };
    assert_eq!(attempt.live_code(&restarted), None);
}

#[test]
fn a_reinstalled_agent_is_reported_as_waiting_with_a_changed_identity() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(true, env!("CARGO_PKG_VERSION"));
    let (agent, _) = fixture.drive(|endpoint| {
        let (mut stored, _) = client::pair_now(&endpoint).map_err(|e| e.to_string())?;
        assert!(matches!(
            client::agent_state(Some(&endpoint)),
            Ok(client::AgentState::Paired(..))
        ));
        client::unpair(Some(&endpoint)).map_err(|e| e.to_string())?;
        // What is left after a reinstall: this side still has the old certificate.
        stored.server_fingerprint = "0".repeat(64);
        makingrest_remote::pin_store::save_harness_pairing(&stored).map_err(|e| e.to_string())?;
        waiting(&endpoint)
    });
    assert!(agent.identity_changed);
}

#[test]
fn a_serving_agent_shows_its_code_and_pairs_only_after_a_person_confirms_it() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(true, env!("CARGO_PKG_VERSION"));
    let config = AgentServerConfig {
        bind: BindMode::Loopback,
        port: 0,
        auto_confirm: false, // `--serve` without `--yes`
        staging_root: fixture.staging.clone(),
        pairing_path: fixture.staging.join("serve-pairing.json"),
        log_path: fixture.staging.join("serve.log"),
        agent_version: env!("CARGO_PKG_VERSION").into(),
        identity: TlsIdentity::generate("makingrest-agent").unwrap(),
        pair_timeout_ms: 120_000,
    };
    let (server, addr) = AgentServer::bind(config, Box::new(FakeDesktop::new(Vec::new()))).unwrap();
    fixture.server = server;
    fixture.endpoint = format!("127.0.0.1:{}", addr.port());
    let mut prompt = makingrest_remote::installer_ui::PairingPrompt::default();
    let begin = |endpoint: String| client::pair_begin(&endpoint).map_err(|e| e.to_string());

    // Enter before there is a code confirms nothing.
    assert!(prompt.tick(&mut fixture.server, true).is_empty());
    let (old, _) = fixture.drive_unconfirmed(begin);
    let lines = prompt.tick(&mut fixture.server, false);
    assert_eq!(lines[0], format!("pair-code {}", old.code));

    // A new attempt replaces the code. Enter was meant for the old one, so it is not used.
    let (attempt, _) = fixture.drive_unconfirmed(begin);
    let lines = prompt.tick(&mut fixture.server, true);
    assert_eq!(lines[0], format!("pair-code {}", attempt.code));
    let (attempt, _) = fixture.drive_unconfirmed(move |_| {
        let early = attempt.wait_until_paired(Duration::from_millis(300));
        assert!(early.is_err(), "paired without a person on the game PC");
        Ok(attempt)
    });
    assert!(!fixture.server.is_paired());

    prompt.tick(&mut fixture.server, true);
    fixture.drive_unconfirmed(move |_| {
        attempt
            .wait_until_paired(Duration::from_secs(5))
            .map_err(|e| e.to_string())
    });
    assert!(fixture.server.is_paired());
    assert_eq!(prompt.tick(&mut fixture.server, false), ["paired"]);
}
