//! The desktop exit test, run against the built binary.
//!
//! The recorded variants use the in memory desktop and the recorded judge, so they need
//! no display, no network, and no key, and CI runs them on every platform. The headed
//! variants drive the real desktop with the helper window. They only run on Windows with
//! `MAKINGREST_HEADED=1`, because they move the mouse and type.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn makingrest() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_makingrest"));
    command
        .env_remove("OPENROUTER_API_KEY")
        .env("MAKINGREST_KEY_STORE", "none")
        .env_remove("MAKINGREST_CONFIG")
        .env_remove("MAKINGREST_HOME");
    command
}

fn run(args: &[&str]) -> Output {
    makingrest()
        .args(args)
        .output()
        .expect("the makingrest binary runs")
}

fn shown(out: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn visual(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/visual")
        .join(name)
        .display()
        .to_string()
}

fn headed() -> bool {
    cfg!(windows) && std::env::var("MAKINGREST_HEADED").as_deref() == Ok("1")
}

fn run_id_from(out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    stderr
        .lines()
        .find_map(|l| l.strip_prefix("run ").map(|id| id.trim().to_string()))
        .expect("the run id is printed")
}

fn log_of(run_id: &str, state: &Path) -> String {
    let out = run(&[
        "log",
        "--run",
        run_id,
        "--state-dir",
        &state.display().to_string(),
    ]);
    assert!(out.status.success(), "{}", shown(&out));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn verify_visual_fails_on_broken_and_passes_on_fixed() {
    let goal = "the heading reads MakingRest";
    let broken = run(&[
        "verify-visual",
        "--image",
        &visual("broken.png"),
        "--goal",
        goal,
        "--model",
        "fake",
    ]);
    assert_eq!(broken.status.code(), Some(6), "{}", shown(&broken));
    assert!(String::from_utf8_lossy(&broken.stdout).contains("MakngRest"));
    let fixed = run(&[
        "verify-visual",
        "--image",
        &visual("fixed.png"),
        "--goal",
        goal,
        "--model",
        "fake",
    ]);
    assert!(fixed.status.success(), "{}", shown(&fixed));

    // The reference diff works on its own as well.
    let against = run(&[
        "verify-visual",
        "--image",
        &visual("broken.png"),
        "--goal",
        goal,
        "--reference",
        &visual("fixed.png"),
    ]);
    assert_eq!(against.status.code(), Some(6), "{}", shown(&against));
    let same = run(&[
        "verify-visual",
        "--image",
        &visual("fixed.png"),
        "--goal",
        goal,
        "--reference",
        &visual("fixed.png"),
    ]);
    assert!(same.status.success(), "{}", shown(&same));

    // A description the recording has no answer for is an error, not a pass.
    let unknown = run(&[
        "verify-visual",
        "--image",
        &visual("fixed.png"),
        "--goal",
        "a cat",
        "--model",
        "fake",
    ]);
    assert!(!unknown.status.success(), "{}", shown(&unknown));
}

#[test]
fn capture_recorded_writes_a_png() {
    let dir = tempfile::tempdir().unwrap();
    let out_file = dir.path().join("frame.png");
    let out = run(&[
        "capture",
        "--recorded",
        "--window",
        "MakingRest Helper",
        "--out",
        &out_file.display().to_string(),
    ]);
    assert!(out.status.success(), "{}", shown(&out));
    let bytes = std::fs::read(&out_file).unwrap();
    assert_eq!(&bytes[1..4], b"PNG");
    assert!(String::from_utf8_lossy(&out.stdout).contains("640x360"));
}

#[test]
fn drive_demo_recorded_types_the_text_and_logs_refusals() {
    let state = tempfile::tempdir().unwrap();
    common::offline(state.path());
    let out = run(&[
        "drive",
        "--demo",
        "--recorded",
        "--state-dir",
        &state.path().display().to_string(),
    ]);
    assert!(out.status.success(), "{}", shown(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("the helper received: \"Hello from MakingRest 3\""),
        "{stdout}"
    );
    let log = log_of(&run_id_from(&out), state.path());
    assert!(log.contains("desktop click: REFUSED"), "{log}");
    assert!(log.contains("desktop press_key: REFUSED"), "{log}");
}

#[test]
fn control_needs_a_window_and_the_stop_command_finds_the_run() {
    let state = tempfile::tempdir().unwrap();
    let s = state.path().display().to_string();
    let out = run(&[
        "run",
        "--goal",
        "x",
        "--model",
        "fake",
        "--allow-control",
        "--state-dir",
        &s,
    ]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--window"),
        "{}",
        shown(&out)
    );
    let out = run(&["stop", "--run", "20990101T000000Z-0000", "--state-dir", &s]);
    assert!(!out.status.success());
}

#[test]
#[ignore = "drives the real desktop; run on Windows with MAKINGREST_HEADED=1 and --ignored"]
fn headed_capture_and_drive_demo() {
    if !headed() {
        eprintln!("skipped: set MAKINGREST_HEADED=1 on Windows to drive the real desktop");
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let s = state.path().display().to_string();
    common::offline(state.path());
    let out = run(&["drive", "--demo", "--state-dir", &s]);
    assert!(out.status.success(), "{}", shown(&out));
    let log = log_of(&run_id_from(&out), state.path());
    assert!(log.contains("REFUSED"), "{log}");

    // Capture a helper window while it is open, then close it.
    let report = state.path().join("report.json");
    let mut helper = Command::new(helper_exe())
        .args([
            "--report",
            &report.display().to_string(),
            "--title",
            "MakingRest Capture Test",
        ])
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
    let frame = state.path().join("frame.png");
    let out = run(&[
        "capture",
        "--window",
        "MakingRest Capture Test",
        "--out",
        &frame.display().to_string(),
    ]);
    let _ = helper.kill();
    let _ = helper.wait();
    assert!(out.status.success(), "{}", shown(&out));
    assert!(frame.is_file());
}

fn helper_exe() -> PathBuf {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_makingrest"));
    exe.with_file_name(format!("makingrest-helper{}", std::env::consts::EXE_SUFFIX))
}
