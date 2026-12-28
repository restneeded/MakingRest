//! The desktop commands: `windows`, `capture`, `drive`, `verify-visual`, and `stop`, and
//! the desktop flags that `run` and `resume` share.

use crate::{
    EXIT_CHECK_FAILED, EchoLog, ModelSpec, build_model, load_config, open_stores, parse_model_spec,
    state_dir_or_default, valid_run_id,
};
use clap::Args;
use makingrest_control::{
    Approval, CaptureTarget, Desktop, FakeDesktop, FakeWindow, HotkeyWatch, STOP_HOTKEY, Scope,
    StopSignal, find_windows, native_desktop,
};
use makingrest_core::desktop::{DesktopSession, DesktopSettings};
use makingrest_core::eventlog::{EventKind, JsonlEventLog, read_events};
use makingrest_core::judge::{ModelJudge, OwnedModelJudge};
use makingrest_core::stuck::StuckConfig;
use makingrest_core::{Outcome, Services, SupervisorSettings, paths, start_run};
use makingrest_goal::GoalContract;
use makingrest_models::config::Config;
use makingrest_models::registry::Overrides;
use makingrest_models::{FakeModel, FakeStep};
use makingrest_perception::{
    DEFAULT_THRESHOLD, Frame, JudgeVerdict, PerceptionError, RecordedJudge, RecordedVerdict, Rect,
    VisualCheck, VisualJudge, run_visual_check,
};
use makingrest_remote::RemoteDesktop;
use makingrest_tools::{ToolContext, Toolbox};
use makingrest_wbcore::WorkbenchSettings;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitCode};
use std::time::{Duration, Instant};

/// Name of the stop file in a run folder. `makingrest stop` creates it.
pub const STOP_FILE: &str = paths::STOP_FILE;
/// Judge spec prefix for a judge that replays a recording.
const RECORDED_PREFIX: &str = "recorded:";
/// Text the drive demo types into the helper.
const DEMO_TEXT: &str = "Hello from MakingRest 3";

/// Desktop flags for `run` and `resume`.
#[derive(Args, Debug, Clone, Default)]
pub struct DesktopArgs {
    /// Let the agent see windows whose title contains this text, ignoring case. Can be
    /// repeated. Dialogs those windows open are included.
    #[arg(long = "window", value_name = "TITLE")]
    pub windows: Vec<String>,
    /// Let the agent see every window of an app, by executable name such as notepad.exe.
    /// Can be repeated. This holds when the window's title changes as the app works.
    #[arg(long = "process", value_name = "EXE")]
    pub processes: Vec<String>,
    /// Let the agent see the whole desktop. Clicks may then land in any window.
    #[arg(long)]
    pub full_screen: bool,
    /// Let the agent use the mouse and keyboard in the approved windows. Without it the
    /// agent can look but not touch. Press Ctrl+Alt+Backspace to stop the run.
    #[arg(long)]
    pub allow_control: bool,
    /// Model that judges visual checks, as <provider>:<model>, or recorded:<file> to
    /// replay recorded verdicts. Defaults to the run's model when it takes images.
    #[arg(long)]
    pub judge_model: Option<String>,
    /// Which monitor to use for looking and acting: `primary` (the default), `all`, an
    /// index as `makingrest windows` lists them, or a stable monitor id. Screenshots show
    /// only that monitor and input outside it is refused.
    #[arg(long, value_name = "MONITOR")]
    pub monitor: Option<String>,
    /// Look at and act on this machine's screen even when the run's target is behind the
    /// paired DMA agent. Without it such a run uses the paired machine's screen.
    #[arg(long)]
    pub local_desktop: bool,
}

impl DesktopArgs {
    fn scope(&self) -> Option<Scope> {
        let mut approvals: Vec<Approval> = self
            .windows
            .iter()
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .map(|t| Approval::Title(t.to_string()))
            .collect();
        approvals.extend(
            self.processes
                .iter()
                .map(|p| p.trim())
                .filter(|p| !p.is_empty())
                .map(|p| Approval::ProcessName(p.to_string())),
        );
        if self.full_screen {
            approvals.push(Approval::FullDesktop);
        }
        (!approvals.is_empty()).then_some(Scope {
            approvals,
            allow_control: self.allow_control,
            monitor: self
                .monitor
                .as_deref()
                .map(makingrest_control::MonitorChoice::parse)
                .unwrap_or_default(),
        })
    }

    /// The desktop settings for a new run, or an error when the flags do not fit.
    pub fn settings(&self, contract: &GoalContract) -> Result<Option<DesktopSettings>, String> {
        let scope = self.scope();
        if scope.is_none() && self.allow_control {
            return Err("--allow-control needs --window <title>, --process <exe>, or --full-screen, so the agent knows where it may act".into());
        }
        if scope.is_none() && self.local_desktop {
            return Err("--local-desktop needs --window <title>, --process <exe>, or --full-screen, so the agent knows what it may see".into());
        }
        if scope.is_none() && contract.needs_screen() {
            return Err("a visual check looks at the screen, so the run needs --window <title>, --process <exe>, or --full-screen".into());
        }
        Ok(scope.map(|scope| DesktopSettings {
            local: self.local_desktop,
            ..DesktopSettings::new(scope)
        }))
    }
}

/// A desktop session for a run, with its stop switch and hotkey.
pub struct DesktopRun {
    pub session: DesktopSession,
    pub stop: StopSignal,
    hotkey: Option<HotkeyWatch>,
}

/// The stop switch for a run: the stop file in its folder, which `makingrest stop` and
/// the app's Stop button write. A stop file left from an earlier stop is removed, so a
/// resumed run does not stop at once.
pub fn stop_signal(run_dir: &Path) -> Result<StopSignal, String> {
    let stop_file = run_dir.join(STOP_FILE);
    if stop_file.exists() {
        fs::remove_file(&stop_file).map_err(|e| {
            format!(
                "could not clear the old stop file {}: {e}",
                stop_file.display()
            )
        })?;
    }
    Ok(StopSignal::new().with_file(&stop_file))
}

/// Opens the desktop for a run: the paired machine's when the run's target is behind the
/// paired DMA agent, otherwise this machine's. The stop file from an earlier stop is
/// removed, so a resumed run does not stop at once.
pub fn open_desktop(
    settings: &DesktopSettings,
    workbench: Option<&WorkbenchSettings>,
    run_dir: &Path,
    workdir: &Path,
    images: bool,
) -> Result<DesktopRun, String> {
    let desktop = choose_desktop(
        settings,
        workbench,
        || native_desktop().map_err(|e| e.to_string()),
        connect_paired,
    )?;
    let mut run = open_with(desktop, settings, run_dir, workdir, images)?;
    // A DMA run draws its overlay on this machine, so its recordings are made here.
    if run.session.paired() {
        match native_desktop() {
            Ok(here) => run.session = run.session.with_overlay_screen(here),
            Err(e) => eprintln!(
                "note: this machine's screen is not available ({e}), so the overlay drawn here cannot be recorded"
            ),
        }
    }
    Ok(run)
}

/// Whether a run with these settings uses the paired machine's screen: its workbench
/// reaches the target through the paired DMA agent and the run did not ask for this
/// machine's screen.
pub fn uses_paired_desktop(
    settings: &DesktopSettings,
    workbench: Option<&WorkbenchSettings>,
) -> bool {
    !settings.local && workbench.is_some_and(WorkbenchSettings::uses_paired_agent)
}

/// Picks the run's desktop backend; the two openers are injected so tests can see which
/// one is used without a screen or an agent.
fn choose_desktop(
    settings: &DesktopSettings,
    workbench: Option<&WorkbenchSettings>,
    local: impl FnOnce() -> Result<Box<dyn Desktop>, String>,
    paired: impl FnOnce(&WorkbenchSettings) -> Result<Box<dyn Desktop>, String>,
) -> Result<Box<dyn Desktop>, String> {
    match workbench {
        Some(wb) if uses_paired_desktop(settings, workbench) => paired(wb),
        _ => local(),
    }
}

/// Connects to the paired agent the workbench uses, through the stored, pinned pairing
/// for its endpoint, and declares the session's installed game there.
fn connect_paired(wb: &WorkbenchSettings) -> Result<Box<dyn Desktop>, String> {
    let typed = |e: makingrest_wbcore::TypedFailure| {
        format!(
            "the paired machine's screen is not available: {}: {} (fix: {}, or pass --local-desktop to use this machine's screen)",
            e.code, e.message, e.fix
        )
    };
    let desktop = RemoteDesktop::connect_stored(wb.remote_endpoint.as_deref())
        .and_then(|d| {
            d.with_target(
                wb.remote_target_exe.as_deref(),
                wb.remote_game_dir.as_deref(),
            )
        })
        .map_err(typed)?;
    Ok(Box::new(desktop))
}

fn open_with(
    desktop: Box<dyn Desktop>,
    settings: &DesktopSettings,
    run_dir: &Path,
    workdir: &Path,
    images: bool,
) -> Result<DesktopRun, String> {
    let stop = stop_signal(run_dir)?;
    let hotkey = if settings.scope.allow_control {
        match stop.watch_hotkey() {
            Ok(watch) => watch,
            Err(e) => {
                eprintln!(
                    "note: the stop hotkey is not available ({e}). Use makingrest stop instead"
                );
                None
            }
        }
    } else {
        None
    };
    let session = DesktopSession::new(
        desktop,
        settings.clone(),
        stop.clone(),
        run_dir.join("screens"),
        workdir,
        images,
    );
    Ok(DesktopRun {
        session,
        stop,
        hotkey,
    })
}

/// Prints what the run may see and do, and how to stop it.
pub fn announce(run: &DesktopRun, run_id: &str) {
    eprintln!(
        "desktop {}: {}, control {}",
        run.session.backend(),
        run.session.settings().scope.describe(),
        if run.session.allow_control() {
            "on"
        } else {
            "off"
        }
    );
    if run.session.allow_control() {
        if run.hotkey.is_some() {
            eprintln!("stop the run with {STOP_HOTKEY} or makingrest stop --run {run_id}");
        } else {
            eprintln!("stop the run with makingrest stop --run {run_id}");
        }
    }
}

/// Builds the judge for visual checks from a spec: a provider model, or a recording.
pub fn build_judge(
    spec: &str,
    config: &Config,
    overrides: &Overrides,
) -> Result<Box<dyn VisualJudge>, String> {
    if let Some(path) = spec.strip_prefix(RECORDED_PREFIX) {
        return Ok(Box::new(
            RecordedJudge::load(Path::new(path)).map_err(|e| e.to_string())?,
        ));
    }
    match parse_model_spec(spec)? {
        ModelSpec::Provider(_) => {
            let model = build_model(parse_model_spec(spec)?, config, overrides, 0)?;
            Ok(Box::new(
                OwnedModelJudge::new(model).map_err(|e| e.to_string())?,
            ))
        }
        _ => Err(format!(
            "`{spec}` cannot judge visual checks. Use a model that takes images, or recorded:<file>"
        )),
    }
}

/// The judge spec a run stores: the flag, or the run's own model when it is a real one.
pub fn judge_spec(flag: Option<&str>, run_spec: &str, images: bool) -> Option<String> {
    if let Some(spec) = flag {
        return Some(match spec.strip_prefix(RECORDED_PREFIX) {
            Some(path) => format!(
                "{RECORDED_PREFIX}{}",
                std::path::absolute(path).map_or_else(|_| path.into(), |p| p.display().to_string())
            ),
            None => spec.to_string(),
        });
    }
    matches!(parse_model_spec(run_spec), Ok(ModelSpec::Provider(_)))
        .then(|| run_spec.to_string())
        .filter(|_| images)
}

// ----- windows -----

pub fn cmd_windows(json_out: bool, at: Option<&str>) -> Result<ExitCode, String> {
    let mut desktop = native_desktop().map_err(|e| e.to_string())?;
    if let Some(point) = at {
        let parsed = point
            .split_once(',')
            .and_then(|(x, y)| Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?)))
            .ok_or_else(|| format!("`{point}` is not a point. Use x,y in physical pixels"))?;
        let under = desktop
            .window_at(parsed.0, parsed.1)
            .map_err(|e| e.to_string())?;
        let windows = desktop.windows().map_err(|e| e.to_string())?;
        match under {
            None => println!("nothing is at ({}, {})", parsed.0, parsed.1),
            Some(id) => match windows.iter().find(|w| w.id == id) {
                Some(w) => println!(
                    "({}, {}) is on {} \"{}\" ({})",
                    parsed.0, parsed.1, w.id, w.title, w.process_name
                ),
                None => println!(
                    "({}, {}) is on window {id}, which is not on the window list (hidden, untitled, a tool window, or an overlay)",
                    parsed.0, parsed.1
                ),
            },
        }
        return Ok(ExitCode::SUCCESS);
    }
    let monitors = desktop.monitors().map_err(|e| e.to_string())?;
    let windows = desktop.windows().map_err(|e| e.to_string())?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"monitors": monitors, "windows": windows}))
                .unwrap_or_default()
        );
        return Ok(ExitCode::SUCCESS);
    }
    print_monitors(&monitors);

    for w in &windows {
        println!(
            "{:>10} {:<20} {:<24} {}{}",
            w.id,
            if w.process_name.is_empty() {
                "?"
            } else {
                &w.process_name
            },
            w.bounds.to_string(),
            w.title,
            if w.foreground { "  (focus)" } else { "" }
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// One line per monitor: index, name, size, position, scale, and stable id.
pub fn print_monitors(monitors: &[makingrest_control::Monitor]) {
    for m in monitors {
        let name = if m.friendly_name.is_empty() {
            m.name.clone()
        } else {
            format!("{} ({})", m.friendly_name, m.name)
        };
        println!(
            "monitor {}{}: {name}, {}x{} at ({}, {}), scale {:.2}, id {}",
            m.index,
            if m.primary { " (primary)" } else { "" },
            m.bounds.width,
            m.bounds.height,
            m.bounds.x,
            m.bounds.y,
            m.scale,
            if m.id.is_empty() { "-" } else { &m.id }
        );
    }
}

/// `makingrest monitors`: lists monitors, or flashes each one's number on its screen.
pub fn cmd_monitors(json_out: bool, identify: bool) -> Result<ExitCode, String> {
    let mut desktop = native_desktop().map_err(|e| e.to_string())?;
    let monitors = desktop.monitors().map_err(|e| e.to_string())?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&monitors).unwrap_or_default()
        );
    } else {
        print_monitors(&monitors);
    }
    if identify {
        desktop
            .identify(std::time::Duration::from_millis(2500))
            .map_err(|e| e.to_string())?;
    }
    Ok(ExitCode::SUCCESS)
}

// ----- capture -----

#[derive(Args)]
pub struct CaptureArgs {
    /// Capture the first window whose title contains this text.
    #[arg(long, conflicts_with = "monitor")]
    window: Option<String>,
    /// Capture one monitor by index, as `makingrest windows` lists them.
    #[arg(long)]
    monitor: Option<usize>,
    /// Where to write the PNG.
    #[arg(long)]
    out: PathBuf,
    /// Capture the in memory desktop the recorded drive demo uses, instead of the real
    /// one. Works on any platform and is what CI runs.
    #[arg(long)]
    recorded: bool,
}

/// The in memory desktop for recorded runs: the helper and a window that is not approved.
fn recorded_desktop(helper_title: &str) -> FakeDesktop {
    let fake = FakeDesktop::new(vec![
        FakeWindow::new(1, helper_title, Rect::new(200, 150, 640, 360)),
        FakeWindow::new(2, "Someone else's notes", Rect::new(900, 150, 500, 400)),
    ]);
    fake.set_foreground(1);
    fake
}

pub fn cmd_capture(args: CaptureArgs) -> Result<ExitCode, String> {
    let mut desktop: Box<dyn Desktop> = if args.recorded {
        Box::new(recorded_desktop("MakingRest Helper"))
    } else {
        native_desktop().map_err(|e| e.to_string())?
    };
    let (target, what) = match (&args.window, args.monitor) {
        (Some(title), _) => {
            let found = find_windows(desktop.as_mut(), title).map_err(|e| e.to_string())?;
            let w = found
                .first()
                .ok_or_else(|| format!("no open window has a title containing \"{title}\""))?;
            (
                CaptureTarget::Window(w.id),
                format!("window \"{}\"", w.title),
            )
        }
        (None, Some(index)) => (CaptureTarget::Monitor(index), format!("monitor {index}")),
        (None, None) => (CaptureTarget::Desktop, "the whole desktop".to_string()),
    };
    let capture = desktop.capture(&target).map_err(|e| e.to_string())?;
    capture.frame.save(&args.out).map_err(|e| e.to_string())?;
    println!(
        "captured {what}: {} by {}, screen hash {}, saved to {}",
        capture.area,
        capture.method,
        capture.frame.screen_hash(),
        args.out.display()
    );
    Ok(ExitCode::SUCCESS)
}

// ----- stop -----

pub fn cmd_stop(
    run_id: &str,
    executor: Option<u32>,
    state_dir: Option<PathBuf>,
) -> Result<ExitCode, String> {
    if !valid_run_id(run_id) {
        return Err(format!("`{run_id}` is not a run id"));
    }
    let state_dir = state_dir_or_default(state_dir)?;
    let dir = paths::run_dir(&state_dir, run_id);
    if !dir.is_dir() {
        return Err(format!("no run `{run_id}` under {}", state_dir.display()));
    }
    if let Some(number) = executor {
        makingrest_core::inbox::stop_executor(&state_dir, run_id, number)?;
        println!(
            "asked executor {number} of run {run_id} to stop. It stops before its next step, and the planner goes on"
        );
        return Ok(ExitCode::SUCCESS);
    }
    let file = dir.join(STOP_FILE);
    fs::write(&file, "stop\n").map_err(|e| format!("could not write {}: {e}", file.display()))?;
    println!("asked run {run_id} to stop. It stops before its next step or desktop action");
    Ok(ExitCode::SUCCESS)
}

// ----- verify-visual -----

#[derive(Args)]
pub struct VerifyVisualArgs {
    /// The image to check.
    #[arg(long)]
    image: PathBuf,
    /// What the image should show, such as "the heading reads MakingRest".
    #[arg(long)]
    goal: String,
    /// A reference image the check image must match.
    #[arg(long)]
    reference: Option<PathBuf>,
    /// Share of pixels that may differ from the reference, from 0 to 1.
    #[arg(long, default_value_t = DEFAULT_THRESHOLD)]
    threshold: f64,
    /// The judge: <provider>:<model> for a live model, or fake to replay the recording.
    /// Without it only the reference is compared.
    #[arg(long)]
    model: Option<String>,
    /// Recorded verdicts for --model fake, and the file --record writes. Defaults to
    /// recorded.json next to the image.
    #[arg(long)]
    recording: Option<PathBuf>,
    /// Save the live model's verdict to the recording, so --model fake can replay it.
    #[arg(long)]
    record: bool,
    #[arg(long)]
    base_url: Option<String>,
    #[arg(long)]
    api_key_env: Option<String>,
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long)]
    state_dir: Option<PathBuf>,
}

/// Passes a live judge's verdicts through and keeps them for a recording.
struct Recorder<'a> {
    inner: &'a mut dyn VisualJudge,
    image: String,
    kept: Vec<RecordedVerdict>,
}

impl VisualJudge for Recorder<'_> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn judge(&mut self, frame: &Frame, description: &str) -> Result<JudgeVerdict, PerceptionError> {
        let verdict = self.inner.judge(frame, description)?;
        self.kept.push(RecordedVerdict {
            frame_hash: frame.exact_hash(),
            description: description.to_string(),
            pass: verdict.passed,
            reason: verdict.reason.clone(),
            model: self.inner.name().to_string(),
            image: self.image.clone(),
        });
        Ok(verdict)
    }
}

pub fn cmd_verify_visual(args: VerifyVisualArgs) -> Result<ExitCode, String> {
    if !(0.0..=1.0).contains(&args.threshold) {
        return Err("--threshold must be between 0 and 1".into());
    }
    let frame = Frame::load(&args.image).map_err(|e| e.to_string())?;
    let reference = match &args.reference {
        Some(path) => Some(Frame::load(path).map_err(|e| e.to_string())?),
        None => None,
    };
    let recording = args.recording.clone().unwrap_or_else(|| {
        args.image
            .parent()
            .unwrap_or(Path::new("."))
            .join("recorded.json")
    });
    let image_name = args
        .image
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let check = VisualCheck {
        description: &args.goal,
        reference: reference.as_ref(),
        threshold: args.threshold,
        use_judge: args.model.is_some() || reference.is_none(),
        pixel_compare: true,
    };

    let outcome = match args.model.as_deref() {
        None if reference.is_none() => {
            return Err(
                "give --reference to compare against, or --model to have a model judge the image"
                    .into(),
            );
        }
        None => run_visual_check(&frame, &check, None).map_err(|e| e.to_string())?,
        Some("fake") => {
            if args.record {
                return Err("--record needs a live model, not fake".into());
            }
            let mut judge = RecordedJudge::load(&recording).map_err(|e| e.to_string())?;
            run_visual_check(&frame, &check, Some(&mut judge)).map_err(|e| e.to_string())?
        }
        Some(spec) => {
            let state_dir = state_dir_or_default(args.state_dir.clone())?;
            let (config, _) = load_config(args.config.clone(), &state_dir)?;
            let overrides = Overrides {
                base_url: args.base_url.clone(),
                api_key_env: args.api_key_env.clone(),
                effort: None,
            };
            let parsed = parse_model_spec(spec)?;
            if !matches!(parsed, ModelSpec::Provider(_)) {
                return Err(format!(
                    "`{spec}` cannot judge images. Use fake or <provider>:<model>"
                ));
            }
            let mut model = build_model(parsed, &config, &overrides, 0)?;
            let mut live = ModelJudge::new(model.as_mut()).map_err(|e| e.to_string())?;
            let mut recorder = Recorder {
                inner: &mut live,
                image: image_name.clone(),
                kept: Vec::new(),
            };
            let outcome =
                run_visual_check(&frame, &check, Some(&mut recorder)).map_err(|e| e.to_string())?;
            if args.record {
                let mut saved = if recording.exists() {
                    RecordedJudge::load(&recording).map_err(|e| e.to_string())?
                } else {
                    RecordedJudge::default()
                };
                for verdict in recorder.kept {
                    saved.insert(verdict);
                }
                saved.save(&recording).map_err(|e| e.to_string())?;
                eprintln!("recorded the verdict in {}", recording.display());
            }
            outcome
        }
    };
    println!(
        "{}: {}",
        if outcome.passed { "passed" } else { "FAILED" },
        outcome.summary
    );
    Ok(if outcome.passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(EXIT_CHECK_FAILED)
    })
}

// ----- drive --demo -----

#[derive(Args)]
pub struct DriveArgs {
    /// Run the built in demo: start the helper window, type a known string into it,
    /// try two actions the guard must refuse, press Done, and compare what the helper
    /// reports with what was typed.
    #[arg(long, required = true)]
    demo: bool,
    /// Use the in memory desktop instead of the real one. Works on any platform and is
    /// what CI runs.
    #[arg(long)]
    recorded: bool,
    /// Path to makingrest-helper. Defaults to the one next to this program.
    #[arg(long)]
    helper: Option<PathBuf>,
    /// Text to type. Defaults to a fixed demo string.
    #[arg(long)]
    text: Option<String>,
    #[arg(long)]
    state_dir: Option<PathBuf>,
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long)]
    quiet: bool,
}

/// The scripted model for the demo: look, find the text box, type, try a click outside
/// the window and a key that leaves it, then press Done.
fn demo_script(text: &str) -> Vec<FakeStep> {
    let call = |name: &str, args: Value| json!({"tool_calls": [{"name": name, "arguments": args}]});
    let steps = json!([
        call("screenshot", json!({})),
        call("ui_tree", json!({})),
        call("type_text", json!({"element": "edit", "text": text})),
        call("click", json!({"x": 100000, "y": 100000})),
        call("press_key", json!({"keys": "win+r"})),
        call("screenshot", json!({})),
        call("ui_tree", json!({"find": "Done"})),
        call("click", json!({"element": "Done"})),
        call(
            "finish",
            json!({"summary": "typed the demo text and pressed Done"})
        ),
    ]);
    serde_json::from_value(steps).expect("the demo script is valid")
}

/// Kills the helper if it is still running when the demo ends, however it ends.
struct HelperProcess(Option<Child>);

impl HelperProcess {
    fn wait_exit(&mut self, limit: Duration) -> bool {
        let Some(child) = self.0.as_mut() else {
            return true;
        };
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                self.0 = None;
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn helper_path(flag: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(path) = flag {
        return Ok(path);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let name = format!("makingrest-helper{}", std::env::consts::EXE_SUFFIX);
    let beside = exe.with_file_name(&name);
    // Test binaries sit one folder down, in deps.
    let above = exe.parent().and_then(Path::parent).map(|p| p.join(&name));
    [Some(beside), above]
        .into_iter()
        .flatten()
        .find(|p| p.is_file())
        .ok_or_else(|| format!("could not find {name} next to makingrest. Build it with cargo build -p makingrest-helper, or pass --helper"))
}

pub fn cmd_drive(args: DriveArgs) -> Result<ExitCode, String> {
    let state_dir = state_dir_or_default(args.state_dir.clone())?;
    let (config, _) = load_config(args.config.clone(), &state_dir)?;
    let text = args.text.clone().unwrap_or_else(|| DEMO_TEXT.to_string());
    if text.is_empty() || text.contains(['\r', '\n']) {
        return Err("--text must be one non empty line".into());
    }
    let run_id = paths::new_run_id();
    let run_dir = paths::run_dir(&state_dir, &run_id);
    fs::create_dir_all(&run_dir).map_err(|e| e.to_string())?;
    let title = format!(
        "MakingRest Helper {}",
        &run_id[run_id.len().saturating_sub(4)..]
    );
    let report_file = run_dir.join("helper-report.json");

    let mut helper = HelperProcess(None);
    let mut fake = None;
    let desktop: Box<dyn Desktop> = if args.recorded {
        let probe = recorded_desktop(&title);
        fake = Some(probe.clone());
        Box::new(probe)
    } else {
        let mut probe = native_desktop().map_err(|e| e.to_string())?;
        if probe.locked() {
            return Err("the screen is locked, so the demo cannot type anywhere. Unlock it and run the demo again, or use --recorded".into());
        }
        let path = helper_path(args.helper.clone())?;
        let child = std::process::Command::new(&path)
            .arg("--report")
            .arg(&report_file)
            .arg("--title")
            .arg(&title)
            .stdout(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("could not start {}: {e}", path.display()))?;
        helper.0 = Some(child);
        let mut desktop = native_desktop().map_err(|e| e.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if !find_windows(desktop.as_mut(), &title)
                .map_err(|e| e.to_string())?
                .is_empty()
            {
                break;
            }
            if Instant::now() > deadline {
                return Err("the helper window did not appear within 15 seconds".into());
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        std::thread::sleep(Duration::from_millis(300));
        desktop
    };

    let settings = DesktopSettings::new(Scope {
        approvals: vec![Approval::Title(title.clone())],
        allow_control: true,
        ..Default::default()
    });
    let mut run = open_with(desktop, &settings, &run_dir, &run_dir, true)?;
    announce(&run, &run_id);
    let log_path = paths::events_path(&state_dir, &run_id);
    let log = JsonlEventLog::create(&log_path).map_err(|e| e.to_string())?;
    eprintln!("run {run_id}");
    eprintln!("log {}", log_path.display());
    let mut echo = EchoLog {
        inner: log,
        quiet: args.quiet,
    };
    let (mut tasks, mut memory) = open_stores(&state_dir, &config)?;
    let mut model = FakeModel::new(demo_script(&text));
    let ctx = ToolContext::new(run_dir.clone());
    let contract = GoalContract::new(
        format!("Type \"{text}\" into the helper window and press Done."),
        20,
        300,
    );
    let supervisor_settings = SupervisorSettings {
        project: "drive-demo".into(),
        project_id: None,
        memory: crate::memory_capture(&config.memory)?,
        compact_at_tokens: makingrest_core::tokens::DEFAULT_COMPACT_AT,
        disk: Default::default(),
        verify_timeout_secs: 60,
        git_checkpoints: false,
        model_spec: None,
        shell_timeout_secs: 60,
        desktop: Some(settings),
        judge_spec: None,
        context_window: None,
        research: true,
        executor_spec: None,
        executor_max_steps: None,
        executor_of: None,
        stuck: StuckConfig::default(),
        run_dir: None,
        workbench: None,
        game_id: None,
        game_dir: None,
        binary_db: None,
    };
    let services = Services {
        model: &mut model,
        tools: &Toolbox::standard(),
        ctx: &ctx,
        log: &mut echo,
        tasks: &mut tasks,
        memory: &mut memory,
        desktop: Some(&mut run.session),
        judge: None,
        reflector: None,
        stop: Some(run.stop.clone()),
        executor: None,
        planner: None,
        launcher: None,
    };
    let report = start_run(services, &run_id, contract, &[], supervisor_settings)
        .map_err(|e| e.to_string())?;

    let received = match &fake {
        Some(probe) => probe
            .closed()
            .into_iter()
            .find(|(id, _)| *id == 1)
            .map(|(_, text)| text),
        None => {
            helper.wait_exit(Duration::from_secs(10));
            fs::read_to_string(&report_file)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .and_then(|v| v["received"].as_str().map(str::to_string))
        }
    };
    drop(helper);
    let events = read_events(&log_path).map_err(|e| e.to_string())?;
    let refusals: Vec<String> = events
        .iter()
        .filter(|e| e.kind == EventKind::Desktop && e.data["refused"] == true)
        .map(|e| {
            format!(
                "{}: {}",
                e.data["tool"].as_str().unwrap_or(""),
                e.data["reason"].as_str().unwrap_or("")
            )
        })
        .collect();
    // The demo has no checks of its own: what the helper received is looked at here.
    let finished = matches!(report.outcome, Outcome::NeedsReview { .. });
    println!(
        "the helper received: {}",
        received
            .as_deref()
            .map_or("nothing (no report)".to_string(), |t| format!("\"{t}\""))
    );
    println!("typed:               \"{text}\"");
    println!("refused and logged:  {}", refusals.len());
    for r in &refusals {
        println!("  {r}");
    }
    let ok = finished && received.as_deref() == Some(text.as_str()) && refusals.len() >= 2;
    if ok {
        println!("drive demo passed. See every step with: makingrest log --run {run_id}");
        Ok(ExitCode::SUCCESS)
    } else {
        println!(
            "drive demo FAILED ({}). See: makingrest log --run {run_id}",
            report.outcome.label()
        );
        Ok(ExitCode::from(EXIT_CHECK_FAILED))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_build_a_scope_or_explain_what_is_missing() {
        let contract = GoalContract::new("look", 5, 60);
        let none = DesktopArgs::default();
        assert_eq!(none.settings(&contract), Ok(None));
        let control_only = DesktopArgs {
            allow_control: true,
            ..DesktopArgs::default()
        };
        assert!(control_only.settings(&contract).is_err());
        let mut visual = GoalContract::new("look", 5, 60);
        visual.add_visual("the page shows a heading");
        assert!(none.settings(&visual).is_err());
        let window = DesktopArgs {
            windows: vec!["Helper".into()],
            allow_control: true,
            ..DesktopArgs::default()
        };
        let settings = window.settings(&visual).unwrap().unwrap();
        assert_eq!(
            settings.scope.approvals,
            vec![Approval::Title("Helper".into())]
        );
        assert!(settings.scope.allow_control);
        // A process name is an approval on its own, and blank names are dropped.
        let process = DesktopArgs {
            processes: vec!["notepad.exe".into(), "  ".into()],
            allow_control: true,
            ..DesktopArgs::default()
        };
        let settings = process.settings(&contract).unwrap().unwrap();
        assert_eq!(
            settings.scope.approvals,
            vec![Approval::ProcessName("notepad.exe".into())]
        );
        // Both kinds together are kept in order.
        let both = DesktopArgs {
            windows: vec!["Helper".into()],
            processes: vec!["notepad.exe".into()],
            ..DesktopArgs::default()
        };
        assert_eq!(
            both.settings(&contract)
                .unwrap()
                .unwrap()
                .scope
                .approvals
                .len(),
            2
        );
    }

    fn helper_settings() -> DesktopSettings {
        DesktopArgs {
            windows: vec!["Game".into()],
            allow_control: true,
            ..DesktopArgs::default()
        }
        .settings(&GoalContract::new("play", 5, 60))
        .unwrap()
        .unwrap()
    }

    fn dma_session() -> WorkbenchSettings {
        WorkbenchSettings {
            mode: makingrest_wbcore::Mode::Dma,
            dma_transport: "Agent".into(),
            dma_launch: "paired".into(),
            remote_endpoint: Some("192.168.1.20:47100".into()),
            remote_target_exe: Some(r"C:\Games\Fixture\game.exe".into()),
            remote_game_dir: Some(r"C:\Games\Fixture".into()),
            ..WorkbenchSettings::default()
        }
    }

    /// Which opener `choose_desktop` used, and what the paired one was given.
    #[derive(Debug, Default, PartialEq)]
    struct Opened {
        local: bool,
        paired: Option<(Option<String>, Option<String>, Option<String>)>,
    }

    fn choose(settings: &DesktopSettings, workbench: Option<&WorkbenchSettings>) -> Opened {
        let opened = std::cell::RefCell::new(Opened::default());
        let desktop = choose_desktop(
            settings,
            workbench,
            || {
                opened.borrow_mut().local = true;
                Ok(Box::new(FakeDesktop::new(vec![])))
            },
            |wb| {
                opened.borrow_mut().paired = Some((
                    wb.remote_endpoint.clone(),
                    wb.remote_target_exe.clone(),
                    wb.remote_game_dir.clone(),
                ));
                Ok(Box::new(FakeDesktop::new(vec![]).paired()))
            },
        )
        .unwrap();
        let opened = opened.into_inner();
        assert_eq!(
            desktop.backend() == "remote",
            opened.paired.is_some(),
            "{opened:?}"
        );
        opened
    }

    #[test]
    fn a_dma_session_through_the_paired_agent_gets_the_paired_machines_screen() {
        let wb = dma_session();
        let opened = choose(&helper_settings(), Some(&wb));
        assert!(!opened.local);
        // The workbench's own endpoint and the session's installed game are what connect.
        assert_eq!(
            opened.paired,
            Some((
                Some("192.168.1.20:47100".into()),
                Some(r"C:\Games\Fixture\game.exe".into()),
                Some(r"C:\Games\Fixture".into()),
            ))
        );
        // The run's session is then a paired one, which is what `open_app` and the
        // prompts key on.
        let dir = tempfile::tempdir().unwrap();
        let desktop = choose_desktop(
            &helper_settings(),
            Some(&wb),
            || panic!("a paired DMA run must not open this machine's screen"),
            |_| Ok(Box::new(FakeDesktop::new(vec![]).paired())),
        )
        .unwrap();
        let run = open_with(desktop, &helper_settings(), dir.path(), dir.path(), true).unwrap();
        assert!(run.session.paired());
        assert_eq!(run.session.backend(), "remote");
    }

    #[test]
    fn ordinary_sessions_and_explicit_local_choices_stay_on_this_machine() {
        let settings = helper_settings();
        assert!(choose(&settings, None).local);
        assert!(choose(&settings, Some(&WorkbenchSettings::default())).local);
        let memprocfs = WorkbenchSettings {
            dma_transport: "memprocfs".into(),
            ..dma_session()
        };
        let local_launch = WorkbenchSettings {
            dma_launch: "local".into(),
            ..dma_session()
        };
        let off = WorkbenchSettings {
            enabled: false,
            ..dma_session()
        };
        for wb in [&memprocfs, &local_launch, &off] {
            assert_eq!(
                choose(&settings, Some(wb)),
                Opened {
                    local: true,
                    paired: None
                },
                "{wb:?}"
            );
        }
        // --local-desktop keeps a paired DMA run on this machine's screen, and it is saved
        // with the run so a resume keeps it too.
        let local = DesktopArgs {
            windows: vec!["Game".into()],
            local_desktop: true,
            ..DesktopArgs::default()
        }
        .settings(&GoalContract::new("play", 5, 60))
        .unwrap()
        .unwrap();
        assert!(local.local);
        assert!(!uses_paired_desktop(&local, Some(&dma_session())));
        assert!(choose(&local, Some(&dma_session())).local);
        let stored = serde_json::to_value(&local).unwrap();
        let resumed: DesktopSettings = serde_json::from_value(stored).unwrap();
        assert!(resumed.local);
        // Older runs saved no such field and are not local-only.
        let mut old = serde_json::to_value(&settings).unwrap();
        assert!(old.get("local").is_none(), "{old}");
        old.as_object_mut().unwrap().remove("local");
        let old: DesktopSettings = serde_json::from_value(old).unwrap();
        assert!(!old.local);
        assert!(uses_paired_desktop(&old, Some(&dma_session())));
        // Without a scope there is no screen at all, and --local-desktop alone says so.
        let alone = DesktopArgs {
            local_desktop: true,
            ..DesktopArgs::default()
        };
        assert!(alone.settings(&GoalContract::new("play", 5, 60)).is_err());
        assert_eq!(
            DesktopArgs::default().settings(&GoalContract::new("play", 5, 60)),
            Ok(None)
        );
    }

    #[test]
    fn the_judge_defaults_to_a_real_run_model_that_takes_images() {
        assert_eq!(
            judge_spec(None, "openrouter:some/model", true),
            Some("openrouter:some/model".into())
        );
        assert_eq!(judge_spec(None, "openrouter:some/model", false), None);
        assert_eq!(judge_spec(None, "fake", true), None);
        assert_eq!(
            judge_spec(Some("ollama:llava"), "fake", false),
            Some("ollama:llava".into())
        );
        assert!(
            judge_spec(Some("recorded:x.json"), "fake", false)
                .unwrap()
                .starts_with("recorded:")
        );
    }
}
