use makingrest_control::{
    Action, CaptureTarget, ControlError, Desktop, FakeDesktop, FakeWindow, Monitor, MouseButton,
    Rect, StopSignal, TreeLimits,
};
use makingrest_remote::crypto::TlsIdentity;
use makingrest_remote::protocol::*;
use makingrest_remote::server::{AgentServer, AgentServerConfig, BindMode};
use makingrest_remote::{RemoteDesktop, client, framing, transport};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

/// How many `record` and `capture` requests the agent has answered or refused.
fn looks(fixture: &Fixture) -> (usize, usize) {
    let log = std::fs::read_to_string(fixture._dir.path().join("agent").join("agent.log")).unwrap();
    let count = |op: &str| {
        log.lines()
            .filter(|line| line.split(|c: char| !c.is_alphanumeric()).any(|w| w == op))
            .count()
    };
    (count("record"), count("capture"))
}

#[test]
fn a_recording_is_timed_on_the_agent_and_takes_one_request() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(false, env!("CARGO_PKG_VERSION"));
    // Each frame carries its number, and one kept from before would show.
    fixture.probe.draw_over(|number, frame| {
        let shade = (number * 40) as u8;
        frame.fill(
            Rect::new(0, 0, frame.width, frame.height),
            [shade, shade, shade, 255],
        );
    });
    fixture.probe.keep_frames(Duration::from_secs(600));
    let due = [0, 250, 500, 750].map(Duration::from_millis);
    let (frames, _) = fixture.drive(move |endpoint| {
        let attempt = client::pair_begin(&endpoint).map_err(|e| e.to_string())?;
        attempt
            .wait_until_paired(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        let pairing = attempt.save().map_err(|e| e.to_string())?;
        let mut d = RemoteDesktop::connect(&endpoint, pairing).map_err(|e| e.to_string())?;
        d.record(&CaptureTarget::Window(10), &due, &StopSignal::new())
            .map_err(|e| e.to_string())
    });
    assert_eq!(frames.len(), 4);
    for (i, taken) in frames.iter().enumerate() {
        let shade = (i as u8 + 1) * 40;
        assert_eq!(
            taken.capture.frame.pixel(5, 5),
            Some([shade, shade, shade, 255]),
            "frame {i}"
        );
        assert_eq!(taken.capture.area, Rect::new(0, 0, 800, 600));
        assert!(taken.at >= due[i], "frame {i} at {:?}", taken.at);
        assert_eq!(
            taken.windows.iter().map(|w| w.id).collect::<Vec<_>>(),
            [10, 11]
        );
    }
    assert!(frames.windows(2).all(|pair| pair[0].at < pair[1].at));
    assert_eq!(fixture.probe.captures(), 4);
    assert_eq!(looks(&fixture), (1, 0));
}

#[test]
fn a_stopped_recording_returns_at_once_and_the_connection_recovers() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(false, env!("CARGO_PKG_VERSION"));
    let ((took, stopped, refused), _) = fixture.drive(|endpoint| {
        let attempt = client::pair_begin(&endpoint).map_err(|e| e.to_string())?;
        attempt
            .wait_until_paired(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        let pairing = attempt.save().map_err(|e| e.to_string())?;
        let mut d = RemoteDesktop::connect(&endpoint, pairing).map_err(|e| e.to_string())?;
        let window = CaptureTarget::Window(10);
        let stop = StopSignal::new();
        let person = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                stop.request();
            })
        };
        let started = Instant::now();
        let due = [Duration::ZERO, Duration::from_millis(2000)];
        let stopped = matches!(d.record(&window, &due, &stop), Err(ControlError::Stopped));
        let took = started.elapsed();
        person.join().unwrap();
        // The same desktop answers again, and the late frames are not taken for its reply.
        d.capture_fresh(&window).map_err(|e| e.to_string())?;
        // Times the agent will not keep are refused before anything is captured.
        let mut refused = Vec::new();
        for due_ms in [
            vec![],
            vec![500, 0],
            vec![0, MAX_RECORD_MS + 1],
            vec![0; 17],
        ] {
            let op = Op::Record {
                target: WireCaptureTarget::from(&window),
                due_ms,
            };
            refused.push(d.request(op).unwrap_err().code);
        }
        Ok::<_, String>((took, stopped, refused))
    });
    assert!(stopped);
    assert!(took < Duration::from_millis(1500), "{took:?}");
    assert_eq!(refused, ["BadRecording"; 4]);
    // The stopped recording was not asked for a second time.
    assert_eq!(fixture.probe.captures(), 3);
}

#[test]
fn a_program_from_the_harness_starts_on_the_agent_before_any_window_is_approved() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(false, env!("CARGO_PKG_VERSION"));
    let staged = fixture.staging.clone();
    let (pid, _) = fixture.drive(move |endpoint| {
        let attempt = client::pair_begin(&endpoint).map_err(|e| e.to_string())?;
        attempt
            .wait_until_paired(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        let pairing = attempt.save().map_err(|e| e.to_string())?;
        let mut d = RemoteDesktop::connect(&endpoint, pairing).map_err(|e| e.to_string())?;
        // The harness's program, a file on this side (the agent exe with --version).
        let local = tempfile::tempdir().map_err(|e| e.to_string())?;
        let program = local.path().join("agent.exe");
        std::fs::copy(env!("CARGO_BIN_EXE_makingrest-agent"), &program)
            .map_err(|e| e.to_string())?;

        // Nothing is approved on the agent, and the program still starts there.
        let pid = d
            .launch_program(&program, &["--version".into()])
            .map_err(|e| e.to_string())?;
        assert!(pid > 0);
        // Starting it approved nothing: input and focus are still refused.
        let focus = d.focus(10).unwrap_err();
        assert!(
            matches!(focus, makingrest_control::ControlError::Refused(_)),
            "{focus:?}"
        );
        let click = d
            .perform(&Action::Click {
                x: 100,
                y: 100,
                button: MouseButton::Left,
                count: 1,
            })
            .unwrap_err();
        assert!(
            matches!(click, makingrest_control::ControlError::Refused(_)),
            "{click:?}"
        );
        // Once the run approves the window, input reaches it, and only inside it.
        d.approve_launched(10).map_err(|e| e.to_string())?;
        d.focus(10).map_err(|e| e.to_string())?;
        d.perform(&Action::TypeText {
            text: "launched".into(),
        })
        .map_err(|e| e.to_string())?;
        assert!(d.focus(11).is_err());
        // Only files the harness staged can start; a path outside staging is refused.
        let outside = d.launch("../agent.exe", &[], None).unwrap_err();
        assert_eq!(outside.code, "BadStagingPath");
        Ok::<_, String>(pid)
    });
    assert!(pid > 0);
    assert_eq!(fixture.probe.text_of(10), "launched");
    // The program was staged in a folder of its own under apps/.
    let apps: Vec<_> = std::fs::read_dir(staged.join("apps"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(apps.len(), 1);
    assert!(apps[0].join("agent.exe").is_file());
}

#[test]
fn a_run_holding_the_paired_desktop_leaves_the_agent_free_for_other_commands() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(false, env!("CARGO_PKG_VERSION"));
    fixture.drive(|endpoint| {
        let attempt = client::pair_begin(&endpoint).map_err(|e| e.to_string())?;
        attempt
            .wait_until_paired(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        let pairing = attempt.save().map_err(|e| e.to_string())?;
        // The run's desktop stays open between its tool calls.
        let mut run =
            RemoteDesktop::connect(&endpoint, pairing.clone()).map_err(|e| e.to_string())?;
        run.windows().map_err(|e| e.to_string())?;
        // Meanwhile the run's shell uses the agent, as `makingrest-wb launch --remote` does.
        let command = RemoteDesktop::connect(&endpoint, pairing)
            .map_err(|e| format!("another command could not reach the agent: {e}"))?;
        command.approve_window(10).map_err(|e| e.to_string())?;
        drop(command);
        // The run goes on, and an action that is not repeated after a lost connection
        // still works as the first thing it does.
        run.focus(10).map_err(|e| e.to_string())?;
        Ok::<_, String>(())
    });
    assert_eq!(fixture.probe.clone().foreground().unwrap(), Some(10));
}

/// A game installed on the agent machine: `game.exe` (a copy of cmd.exe, so it keeps
/// running until killed), `tools\helper.exe` inside the game folder, and a program
/// outside it.
#[cfg(windows)]
struct InstalledGame {
    _root: tempfile::TempDir,
    dir: PathBuf,
    exe: PathBuf,
    helper: PathBuf,
    outside: PathBuf,
}

#[cfg(windows)]
impl InstalledGame {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("Games").join("Fixture Game");
        std::fs::create_dir_all(dir.join("tools")).unwrap();
        let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let exe = dir.join("game.exe");
        std::fs::copy(PathBuf::from(system).join(r"System32\cmd.exe"), &exe).unwrap();
        let helper = dir.join("tools").join("helper.exe");
        std::fs::copy(env!("CARGO_BIN_EXE_makingrest-agent"), &helper).unwrap();
        std::fs::write(dir.join("readme.txt"), "not a program").unwrap();
        let elsewhere = root.path().join("Elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let outside = elsewhere.join("other.exe");
        std::fs::copy(env!("CARGO_BIN_EXE_makingrest-agent"), &outside).unwrap();
        Self {
            _root: root,
            dir,
            exe,
            helper,
            outside,
        }
    }
}

#[cfg(windows)]
fn text(path: &std::path::Path) -> String {
    path.display().to_string()
}

#[cfg(windows)]
#[test]
fn the_sessions_installed_game_starts_in_place_and_outside_paths_are_refused() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(false, env!("CARGO_PKG_VERSION"));
    let game = InstalledGame::new();
    let (exe, dir, helper, outside) = (
        text(&game.exe),
        text(&game.dir),
        text(&game.helper),
        text(&game.outside),
    );
    let ((pid, helper_pid), _) = fixture.drive(move |endpoint| {
        let attempt = client::pair_begin(&endpoint).map_err(|e| e.to_string())?;
        attempt
            .wait_until_paired(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        let pairing = attempt.save().map_err(|e| e.to_string())?;
        let d = RemoteDesktop::connect(&endpoint, pairing.clone()).map_err(|e| e.to_string())?;
        // With no target declared, nothing installed can start.
        let unset = d.launch_target(&exe, &[]).unwrap_err();
        assert_eq!(unset.code, "TargetNotSet");
        assert_eq!(d.installed_target(), None);

        let mut d = d
            .with_target(Some(&exe), Some(&dir))
            .map_err(|e| e.to_string())?;
        let declared = d.installed_target().unwrap();
        assert_eq!(declared.exe.as_deref(), Some(exe.as_str()));
        assert_eq!(declared.dir.as_deref(), Some(dir.as_str()));

        // The configured game program starts in place, through the Desktop hook too.
        let pid = d
            .launch_installed(&exe, &["/c".into(), "ping -n 20 127.0.0.1 >NUL".into()])
            .map_err(|e| e.to_string())?;
        assert!(pid > 0);
        // Starting it approved nothing; once the run approves its window, input works.
        assert!(matches!(
            d.focus(10).unwrap_err(),
            makingrest_control::ControlError::Refused(_)
        ));
        d.approve_launched(10).map_err(|e| e.to_string())?;
        d.focus(10).map_err(|e| e.to_string())?;
        // A program inside the game folder starts too.
        let helper_pid = d
            .launch_target(&helper, &["--version".into()])
            .map_err(|e| e.to_string())?;

        // Everything else is refused, before anything runs.
        let refused = |path: &str| d.launch_target(path, &[]).unwrap_err().code;
        assert_eq!(refused(&outside), "OutsideTarget");
        let escape = format!(r"{dir}\..\..\Elsewhere\other.exe");
        assert_eq!(refused(&escape), "BadTargetPath");
        let unc = format!(r"\\127.0.0.1\{}", exe.replacen(':', "$", 1));
        assert_eq!(refused(&unc), "BadTargetPath");
        assert_eq!(refused(r"\\?\C:\Windows\System32\cmd.exe"), "BadTargetPath");
        assert_eq!(refused(r"\\.\C:\Windows\System32\cmd.exe"), "BadTargetPath");
        assert_eq!(refused(r"Games\Fixture Game\game.exe"), "BadTargetPath");
        assert_eq!(refused(&format!(r"{dir}\readme.txt")), "BadTargetPath");
        assert_eq!(refused(&format!("{exe}:stream")), "BadTargetPath");
        let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        assert_eq!(
            refused(&format!(r"{system}\System32\cmd.exe")),
            "OutsideTarget"
        );
        // The guard-side check refuses an outside path without asking the agent.
        assert!(!d.installed_target().unwrap().covers(&outside));

        // The declaration cannot be widened on this connection, and broad folders are
        // refused outright.
        let widen = d
            .request(Op::SetTarget {
                exe: None,
                dir: Some(text(std::path::Path::new(&outside).parent().unwrap())),
            })
            .unwrap_err();
        assert_eq!(widen.code, "TargetAlreadySet");
        for broad in [r"C:\".to_string(), system.clone()] {
            let e = d
                .request(Op::SetTarget {
                    exe: None,
                    dir: Some(broad.clone()),
                })
                .unwrap_err();
            assert_eq!(e.code, "BadTargetPath", "{broad}");
        }
        let missing = d
            .request(Op::SetTarget {
                exe: Some(format!(r"{dir}\missing.exe")),
                dir: None,
            })
            .unwrap_err();
        assert_eq!(missing.code, "BadTargetPath");

        // Shutdown ends the program it started.
        d.end_program(pid).map_err(|e| e.to_string())?;
        drop(d);

        // A new connection starts with no target: it is per session.
        let d2 = RemoteDesktop::connect(&endpoint, pairing).map_err(|e| e.to_string())?;
        assert_eq!(
            d2.launch_target(&exe, &[]).unwrap_err().code,
            "TargetNotSet"
        );
        Ok::<_, String>((pid, helper_pid))
    });
    assert!(pid > 0 && helper_pid > 0);
    let mut probe = fixture.probe.clone();
    assert_eq!(probe.foreground().unwrap(), Some(10));
}

/// Pairs with the agent at `endpoint` and declares `exe` and `dir` there.
#[cfg(windows)]
fn paired_with_target(
    endpoint: &str,
    exe: Option<&str>,
    dir: Option<&str>,
) -> Result<RemoteDesktop, String> {
    let attempt = client::pair_begin(endpoint).map_err(|e| e.to_string())?;
    attempt
        .wait_until_paired(Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    let pairing = attempt.save().map_err(|e| e.to_string())?;
    RemoteDesktop::connect(endpoint, pairing)
        .and_then(|d| d.with_target(exe, dir))
        .map_err(|e| e.to_string())
}

#[cfg(windows)]
fn info(d: &RemoteDesktop, path: &str) -> Result<StageSpec, String> {
    let value = d
        .request(Op::TargetFileInfo { path: path.into() })
        .map_err(|e| e.code)?;
    serde_json::from_value(value).map_err(|e| e.to_string())
}

#[cfg(windows)]
fn read(d: &RemoteDesktop, path: &str, offset: u64, len: u32) -> Result<Vec<u8>, String> {
    use base64::Engine;
    let op = Op::ReadTargetFile {
        path: path.into(),
        offset,
        len,
    };
    let value = d.request(op).map_err(|e| e.code)?;
    let chunk: TargetFileChunk = serde_json::from_value(value).map_err(|e| e.to_string())?;
    assert_eq!(chunk.offset, offset);
    base64::engine::general_purpose::STANDARD
        .decode(chunk.data)
        .map_err(|e| e.to_string())
}

/// The code both target reads refuse `path` with.
#[cfg(windows)]
fn read_refusal(d: &RemoteDesktop, path: &str) -> String {
    let code = info(d, path).unwrap_err();
    assert_eq!(read(d, path, 0, 16).unwrap_err(), code, "{path}");
    code
}

#[cfg(windows)]
#[test]
fn target_read_returns_declared_game_files_with_size_and_hash() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(false, env!("CARGO_PKG_VERSION"));
    let game = InstalledGame::new();
    let nested = game.dir.join(r"Game_Data\il2cpp_data\Metadata");
    std::fs::create_dir_all(&nested).unwrap();
    let metadata: Vec<u8> = (0..MAX_READ_CHUNK + 1000)
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(nested.join("global-metadata.dat"), &metadata).unwrap();
    std::fs::write(game.dir.join("GameAssembly.DLL"), b"library").unwrap();
    std::fs::write(game.dir.join("empty.dat"), b"").unwrap();
    let files: Vec<(String, Vec<u8>)> = [
        game.exe.clone(),
        game.dir.join("GameAssembly.DLL"),
        nested.join("global-metadata.dat"),
        game.dir.join("empty.dat"),
    ]
    .iter()
    .map(|path| (text(path), std::fs::read(path).unwrap()))
    .collect();
    let (exe, dir) = (text(&game.exe), text(&game.dir));
    // No window is approved, since reading touches none.
    fixture.drive(move |endpoint| {
        let d = paired_with_target(&endpoint, Some(&exe), Some(&dir))?;
        for (path, bytes) in &files {
            let spec = info(&d, path)?;
            assert_eq!(spec.size, bytes.len() as u64, "{path}");
            assert_eq!(spec.sha256, client::sha256_hex(bytes), "{path}");
            assert!(std::path::Path::new(&spec.path).is_absolute());
            assert!(!spec.path.starts_with(r"\\"), "{}", spec.path);
            let mut copy = Vec::new();
            loop {
                let part = read(&d, path, copy.len() as u64, MAX_READ_CHUNK)?;
                if part.is_empty() {
                    break;
                }
                copy.extend(part);
            }
            assert!(copy == *bytes, "{path} was not copied exactly");
        }
        Ok(())
    });
}

#[cfg(windows)]
#[test]
fn target_read_needs_a_declared_program_inside_a_declared_folder() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(false, env!("CARGO_PKG_VERSION"));
    let game = InstalledGame::new();
    let (exe, dir, outside) = (text(&game.exe), text(&game.dir), text(&game.outside));
    fixture.drive(move |endpoint| {
        let d = paired_with_target(&endpoint, None, None)?;
        assert_eq!(read_refusal(&d, &exe), "TargetNotSet");
        let pairing = d.pairing().clone();
        drop(d);
        for (declared_exe, declared_dir, code) in [
            (Some(&exe), None, "TargetNotSet"),
            (None, Some(&dir), "TargetNotSet"),
            (Some(&outside), Some(&dir), "OutsideTarget"),
        ] {
            let d = RemoteDesktop::connect(&endpoint, pairing.clone())
                .and_then(|d| {
                    d.with_target(
                        declared_exe.map(String::as_str),
                        declared_dir.map(String::as_str),
                    )
                })
                .map_err(|e| e.to_string())?;
            assert_eq!(read_refusal(&d, &exe), code);
        }
        Ok(())
    });
}

#[cfg(windows)]
#[test]
fn target_read_refuses_paths_outside_the_game_and_other_file_types() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(false, env!("CARGO_PKG_VERSION"));
    let game = InstalledGame::new();
    // A folder in the game that is really the one outside it.
    let link = game.dir.join("linked");
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&link)
        .arg(game.outside.parent().unwrap())
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    assert!(link.join("other.exe").is_file());
    std::fs::create_dir(game.dir.join("folder.dat")).unwrap();
    std::fs::write(game.dir.join("noextension"), b"x").unwrap();
    let (exe, dir, outside) = (text(&game.exe), text(&game.dir), text(&game.outside));
    fixture.drive(move |endpoint| {
        let d = paired_with_target(&endpoint, Some(&exe), Some(&dir))?;
        for (path, code) in [
            (outside.clone(), "OutsideTarget"),
            (format!(r"{dir}\linked\other.exe"), "OutsideTarget"),
            (format!(r"{dir}\..\..\Elsewhere\other.exe"), "BadTargetPath"),
            (
                format!(r"\\127.0.0.1\{}", exe.replacen(':', "$", 1)),
                "BadTargetPath",
            ),
            (format!(r"\\?\{exe}"), "BadTargetPath"),
            (r"Games\Fixture Game\game.exe".into(), "BadTargetPath"),
            (format!("{exe}:stream.dat"), "BadTargetPath"),
            (dir.clone(), "BadTargetPath"),
            (format!(r"{dir}\folder.dat"), "BadTargetPath"),
            (format!(r"{dir}\missing.dat"), "BadTargetPath"),
            (format!(r"{dir}\readme.txt"), "TargetFileTypeRefused"),
            (format!(r"{dir}\noextension"), "TargetFileTypeRefused"),
        ] {
            assert_eq!(read_refusal(&d, &path), code, "{path}");
        }
        Ok(())
    });
}

#[cfg(windows)]
#[test]
fn target_read_refuses_oversized_files_and_bad_ranges() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(false, env!("CARGO_PKG_VERSION"));
    let game = InstalledGame::new();
    let huge = game.dir.join("huge.dat");
    let file = std::fs::File::create(&huge).unwrap();
    // Sparse, so the size takes no room on the disk.
    let sparse = std::process::Command::new("fsutil")
        .args(["sparse", "setflag"])
        .arg(&huge)
        .output()
        .unwrap();
    assert!(sparse.status.success(), "{sparse:?}");
    file.set_len(MAX_TARGET_FILE_BYTES + 1).unwrap();
    drop(file);
    let small = game.dir.join("small.dat");
    std::fs::write(&small, b"0123456789").unwrap();
    let (exe, dir) = (text(&game.exe), text(&game.dir));
    let (huge, small) = (text(&huge), text(&small));
    fixture.drive(move |endpoint| {
        let d = paired_with_target(&endpoint, Some(&exe), Some(&dir))?;
        assert_eq!(read_refusal(&d, &huge), "TargetFileTooLarge");
        for (offset, len) in [
            (0, 0),
            (0, MAX_READ_CHUNK + 1),
            (0, u32::MAX),
            (11, 1),
            (u64::MAX, 1),
        ] {
            assert_eq!(
                read(&d, &small, offset, len).unwrap_err(),
                "BadReadRange",
                "{offset}+{len}"
            );
        }
        // Inside the file, across its end, and exactly at it.
        assert_eq!(read(&d, &small, 2, 3)?, b"234");
        assert_eq!(read(&d, &small, 8, MAX_READ_CHUNK)?, b"89");
        assert_eq!(read(&d, &small, 10, 1)?, b"");
        Ok(())
    });
}

#[cfg(windows)]
#[test]
fn declared_game_files_are_fetched_whole_and_only_within_the_callers_limit() {
    let _env = ENV_LOCK.lock().unwrap();
    let mut fixture = Fixture::start(false, env!("CARGO_PKG_VERSION"));
    let game = InstalledGame::new();
    let big: Vec<u8> = (0..2 * MAX_READ_CHUNK + 1000)
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(game.dir.join("big.exe"), &big).unwrap();
    std::fs::write(game.dir.join("global-metadata.dat"), &big[1..]).unwrap();
    std::fs::write(
        game.dir.join("exact.dat"),
        &big[..2 * MAX_READ_CHUNK as usize],
    )
    .unwrap();
    std::fs::write(game.dir.join("empty.dat"), b"").unwrap();
    let out = tempfile::tempdir().unwrap();
    let to = out.path().to_path_buf();
    let (exe, dir, from) = (text(&game.exe), text(&game.dir), game.dir.clone());
    fixture.drive(move |endpoint| {
        let d = paired_with_target(&endpoint, Some(&exe), Some(&dir))?;
        let stop = StopSignal::new();
        let left = || std::fs::read_dir(&to).unwrap().count();

        // One byte over the limit, a refusal by the agent, and a stop from before.
        let dest = to.join("big.exe");
        let remote = text(&from.join("big.exe"));
        let size = big.len() as u64;
        let code = |remote: &str, max: u64, stop: &StopSignal| {
            d.fetch_target_file(remote, &dest, max, stop)
                .unwrap_err()
                .code
        };
        assert_eq!(code(&remote, size - 1, &stop), "TargetFileTooLarge");
        assert_eq!(
            code(&text(&from.join("readme.txt")), size, &stop),
            "TargetFileTypeRefused"
        );
        let stopped = StopSignal::new();
        stopped.request();
        assert_eq!(code(&remote, size, &stopped), "Stopped");
        assert_eq!(left(), 0);

        // An earlier copy is replaced.
        std::fs::write(&dest, b"earlier copy").unwrap();
        let names = ["big.exe", "global-metadata.dat", "exact.dat", "empty.dat"];
        for name in names {
            let bytes = std::fs::read(from.join(name)).unwrap();
            let spec = d
                .fetch_target_file(
                    &text(&from.join(name)),
                    &to.join(name),
                    bytes.len() as u64,
                    &stop,
                )
                .map_err(|e| e.to_string())?;
            assert_eq!(spec.size, bytes.len() as u64, "{name}");
            assert_eq!(spec.sha256, client::sha256_hex(&bytes), "{name}");
            assert!(std::fs::read(to.join(name)).unwrap() == bytes, "{name}");
        }
        assert_eq!(left(), names.len());

        // A destination that cannot be replaced leaves no partial copy either.
        let folder = to.join("folder.dat");
        std::fs::create_dir(&folder).unwrap();
        let e = d
            .fetch_target_file(&text(&from.join("empty.dat")), &folder, 0, &stop)
            .unwrap_err();
        assert_eq!(e.code, "CopyWriteFailed");
        assert_eq!(left(), names.len() + 1);
        Ok(())
    });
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
