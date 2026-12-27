//! Desktop backends for MakingRest: screen capture, mouse and keyboard input, UI trees,
//! and the guard that keeps every action inside the windows a person approved.
//!
//! The `Desktop` trait is the seam between the runtime and a platform. The Windows
//! backend is the one that ships. A backend for another platform, or one that talks to
//! an outside driver, implements the same trait and nothing above it changes. `FakeDesktop`
//! implements it with a scripted window so tests and CI run without a display.
//!
//! Coordinates everywhere in this crate are physical pixels on the virtual desktop: the
//! origin is the top left of the primary monitor, and monitors to its left or above it
//! have negative coordinates. The Windows backend makes the process per monitor DPI
//! aware before it does anything, so these are real device pixels and not scaled ones.

mod fake;
mod guard;
mod keys;
mod monitors;
mod stop;
#[cfg(windows)]
mod windows;

pub use fake::{FakeDesktop, FakeWindow};
pub use guard::{Approval, Guard, Scope};
pub use keys::{Key, KeyCombo, parse_combo};
pub use makingrest_perception::{Frame, Rect};
pub use monitors::{
    MonitorChoice, ResolvedMonitor, clip_to_monitor, desktop_to_image, image_to_desktop,
    resolve_monitor,
};
pub use stop::{HotkeyWatch, STOP_HOTKEY, StopSignal};

use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
    MacOs,
    Other,
}

impl Platform {
    /// The platform this binary was built for.
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Platform::Windows
        } else if cfg!(target_os = "linux") {
            Platform::Linux
        } else if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Other
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "left" => Some(MouseButton::Left),
            "right" => Some(MouseButton::Right),
            "middle" => Some(MouseButton::Middle),
            _ => None,
        }
    }
}

/// One thing the agent can do to the desktop. Points are physical desktop pixels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    MouseMove {
        x: i32,
        y: i32,
    },
    /// Moves to the point, then presses and releases the button `count` times.
    Click {
        x: i32,
        y: i32,
        button: MouseButton,
        count: u32,
    },
    /// Presses at one point, moves to another, and releases.
    Drag {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
    },
    /// Types text as Unicode characters into whatever has keyboard focus.
    TypeText {
        text: String,
    },
    /// Presses a key or a combination such as `ctrl+s`, then releases it.
    Key {
        combo: String,
    },
    /// Scrolls at a point. Positive `dy` scrolls down, positive `dx` scrolls right, in
    /// notches of the wheel.
    Scroll {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
    },
}

impl Action {
    /// The point the action lands on, for actions that have one.
    pub fn points(&self) -> Vec<(i32, i32)> {
        match self {
            Action::MouseMove { x, y }
            | Action::Click { x, y, .. }
            | Action::Scroll { x, y, .. } => {
                vec![(*x, *y)]
            }
            Action::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
            } => vec![(*from_x, *from_y), (*to_x, *to_y)],
            Action::TypeText { .. } | Action::Key { .. } => Vec::new(),
        }
    }

    pub fn uses_keyboard(&self) -> bool {
        matches!(self, Action::TypeText { .. } | Action::Key { .. })
    }

    /// A short description for logs. Typed text is shown by length only, since it can be
    /// a password the person asked the agent to enter.
    pub fn describe(&self) -> String {
        match self {
            Action::MouseMove { x, y } => format!("move the mouse to ({x}, {y})"),
            Action::Click {
                x,
                y,
                button,
                count,
            } => {
                let times = match count {
                    1 => String::new(),
                    2 => " twice".into(),
                    n => format!(" {n} times"),
                };
                format!("{button:?} click at ({x}, {y}){times}").to_lowercase()
            }
            Action::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
            } => format!("drag from ({from_x}, {from_y}) to ({to_x}, {to_y})"),
            Action::TypeText { text } => format!("type {} characters", text.chars().count()),
            Action::Key { combo } => format!("press {combo}"),
            Action::Scroll { x, y, dx, dy } => format!("scroll ({dx}, {dy}) at ({x}, {y})"),
        }
    }
}

/// A monitor and where it sits on the virtual desktop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Monitor {
    pub index: usize,
    /// The system device name, such as `\\.\DISPLAY1` on Windows.
    pub name: String,
    /// The monitor's own name, such as `DELL U2720Q`, when the system reports one.
    #[serde(default)]
    pub friendly_name: String,
    /// A stable id for this monitor, such as its device path on Windows. Saved in
    /// config.toml so the same monitor is found again after a restart.
    #[serde(default)]
    pub id: String,
    pub bounds: Rect,
    /// The part not covered by the taskbar.
    pub work_area: Rect,
    /// Display scaling, 1.0 at 96 DPI and 2.0 at 200 percent.
    pub scale: f64,
    pub primary: bool,
}

/// A top level window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    /// The window handle on Windows. Stable for as long as the window exists.
    pub id: u64,
    pub title: String,
    pub process_id: u32,
    /// The executable name without its folder, such as `notepad.exe`, when it can be read.
    pub process_name: String,
    /// The visible frame, without the invisible resize border Windows adds.
    pub bounds: Rect,
    pub minimized: bool,
    pub foreground: bool,
    /// The window that owns this one, such as the main window of a dialog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<u64>,
}

/// What to capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    /// Every monitor, as one frame covering the virtual desktop.
    Desktop,
    /// One monitor by index, as listed by `Desktop::monitors`.
    Monitor(usize),
    /// One window by id. Windows that are covered by others are still captured when the
    /// backend can ask the window to draw itself.
    Window(u64),
    /// A rectangle of the desktop.
    Region(Rect),
}

/// A captured frame and the desktop rectangle it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    pub frame: Frame,
    /// Where the frame's pixels sit on the desktop. Frame pixel (0, 0) is `area.x`,
    /// `area.y`, one to one in physical pixels.
    pub area: Rect,
    /// Which capture path produced the frame, such as `dxgi`, `gdi`, or `print_window`.
    pub method: String,
}

/// One frame of a recording made with `Desktop::record`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedCapture {
    pub capture: Capture,
    /// How long after the recording began this frame was really taken.
    pub at: Duration,
    /// Every window on the desktop, front to back, right after this frame, which tells
    /// the guard what may have covered it.
    pub windows: Vec<WindowInfo>,
}

/// How often a recording that waits for its next frame looks at the stop switch.
const STOP_POLL: Duration = Duration::from_millis(20);

/// Records `target` on `desktop` with a fresh capture at each of the `due` times, counted
/// from now. A capture that takes long delays the ones after it but does not move the
/// times they are due, so delays do not add up. This is `Desktop::record` for a backend
/// that runs on the machine it shows.
pub fn record_frames(
    desktop: &mut dyn Desktop,
    target: &CaptureTarget,
    due: &[Duration],
    stop: &StopSignal,
) -> Result<Vec<TimedCapture>, ControlError> {
    let started = Instant::now();
    let mut frames = Vec::with_capacity(due.len());
    for due in due {
        loop {
            if stop.is_stopped() {
                return Err(ControlError::Stopped);
            }
            let left = due.saturating_sub(started.elapsed());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(STOP_POLL));
        }
        let at = started.elapsed();
        let capture = desktop.capture_fresh(target)?;
        let windows = desktop.windows()?;
        frames.push(TimedCapture {
            capture,
            at,
            windows,
        });
    }
    Ok(frames)
}

/// A line of text read off the screen by text recognition, for windows such as games
/// that draw their own interface and expose no accessibility tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextLine {
    pub text: String,
    /// Where the line sits: in frame pixels from `Control::read_text`, on the desktop
    /// from the guard.
    pub bounds: Rect,
}

/// One element of a window's accessibility tree.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiNode {
    /// Control type, such as `button`, `edit`, `document`, or `menu item`.
    pub role: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub automation_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub class_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<Rect>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub focused: bool,
    /// Text of an edit or document, or the value of a slider or combo box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The tooltip or hint text, which often says what a button without a name does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// `on`, `off`, or `indeterminate` for a check box, radio button, or toggle button.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle: Option<String>,
    /// For a list item, tab item, or tree item: whether it is selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    /// `expanded`, `collapsed`, or `partially expanded` for a menu, combo box, or tree item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    /// A password field. Its text is never read, since the tree may be shown to a model.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub password: bool,
    /// The value was longer than the tree limit and was cut.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<UiNode>,
}

fn yes() -> bool {
    true
}

impl UiNode {
    /// Every node in the tree, depth first, with its depth.
    pub fn walk(&self) -> Vec<(usize, &UiNode)> {
        let mut out = Vec::new();
        fn visit<'a>(node: &'a UiNode, depth: usize, out: &mut Vec<(usize, &'a UiNode)>) {
            out.push((depth, node));
            for child in &node.children {
                visit(child, depth + 1, out);
            }
        }
        visit(self, 0, &mut out);
        out
    }

    pub fn count(&self) -> usize {
        1 + self.children.iter().map(UiNode::count).sum::<usize>()
    }
}

/// How much of a UI tree to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeLimits {
    pub max_depth: usize,
    pub max_nodes: usize,
    /// Longest value text kept per node.
    pub max_value_chars: usize,
}

impl Default for TreeLimits {
    fn default() -> Self {
        Self {
            max_depth: 12,
            max_nodes: 400,
            max_value_chars: 2_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    /// The backend cannot do this here, such as desktop control on Linux today.
    Unsupported(String),
    /// The guard refused the action because it falls outside the approved scope.
    Refused(String),
    /// The person pressed the stop hotkey or asked the run to stop.
    Stopped,
    NotFound(String),
    /// The window or element was there and is not any more.
    Gone(String),
    /// The action took too long, such as waiting for a window to stop changing.
    Timeout(String),
    Failed(String),
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ControlError::Unsupported(m) => write!(f, "not supported here: {m}"),
            ControlError::Refused(m) => write!(f, "refused: {m}"),
            ControlError::Stopped => write!(f, "stopped: the person asked the run to stop"),
            ControlError::NotFound(m) => write!(f, "not found: {m}"),
            ControlError::Gone(m) => write!(f, "gone: {m}"),
            ControlError::Timeout(m) => write!(f, "timed out: {m}"),
            ControlError::Failed(m) => write!(f, "action failed: {m}"),
        }
    }
}

impl std::error::Error for ControlError {}

/// One desktop backend. Implemented per platform, and by `FakeDesktop` for tests.
///
/// Backends do what they are told. Scope checks live in `Guard`, which wraps a backend,
/// so a new backend gets the same safety rules without writing them again.
pub trait Desktop {
    /// A short label, such as `windows` or `fake`.
    fn backend(&self) -> &str;
    fn monitors(&mut self) -> Result<Vec<Monitor>, ControlError>;
    /// Visible top level windows with a title, front to back.
    fn windows(&mut self) -> Result<Vec<WindowInfo>, ControlError>;
    /// Where one window's visible frame is now, or None when the window is gone. It is
    /// for checking on a window already listed, and costs far less than listing them all.
    /// Backends that cannot ask about one window say it is unsupported.
    fn window_bounds(&mut self, _window: u64) -> Result<Option<Rect>, ControlError> {
        Err(ControlError::Unsupported(
            "this backend only lists every window".into(),
        ))
    }
    /// The top level window under a desktop point.
    fn window_at(&mut self, x: i32, y: i32) -> Result<Option<u64>, ControlError>;
    /// The top level window that would receive mouse input at a point, skipping
    /// click-through (`WS_EX_TRANSPARENT`) overlays. Backends that cannot tell fall back
    /// to `window_at`.
    fn window_at_input(&mut self, x: i32, y: i32) -> Result<Option<u64>, ControlError> {
        self.window_at(x, y)
    }
    /// Whether mouse input on this window passes through to the window beneath it.
    fn window_passes_input(&mut self, _window: u64) -> Result<bool, ControlError> {
        Ok(false)
    }
    fn foreground(&mut self) -> Result<Option<u64>, ControlError>;
    /// Restores and brings a window to the front.
    fn focus(&mut self, window: u64) -> Result<(), ControlError>;
    fn capture(&mut self, target: &CaptureTarget) -> Result<Capture, ControlError>;
    /// `capture`, but never answered with a frame kept from an earlier call. Telling
    /// whether the screen has stopped changing needs two real looks at it. Backends that
    /// keep no frames have nothing to do here.
    fn capture_fresh(&mut self, target: &CaptureTarget) -> Result<Capture, ControlError> {
        self.capture(target)
    }
    /// Captures `target` anew at each of the `due` times, counted from when the recording
    /// begins, and returns the frames in that order. It is for a backend whose machine is
    /// another one, which can keep to the times there in a single exchange. Any other says
    /// it is unsupported, and the caller captures the frames one by one. A recording ends
    /// early with `Stopped` once `stop` is set.
    fn record(
        &mut self,
        target: &CaptureTarget,
        due: &[Duration],
        stop: &StopSignal,
    ) -> Result<Vec<TimedCapture>, ControlError> {
        let _ = (target, due, stop);
        Err(ControlError::Unsupported(
            "this backend leaves timing the frames to the caller".into(),
        ))
    }
    fn perform(&mut self, action: &Action) -> Result<(), ControlError>;
    fn ui_tree(&mut self, window: u64, limits: TreeLimits) -> Result<UiNode, ControlError>;
    /// `ui_tree` for a caller that can wait only this long, which gets what was read by
    /// then. A backend that cannot stop early reads the whole tree, however long it takes.
    fn ui_tree_within(
        &mut self,
        window: u64,
        limits: TreeLimits,
        _time: std::time::Duration,
    ) -> Result<UiNode, ControlError> {
        self.ui_tree(window, limits)
    }
    /// Reads the text in a captured frame with the system's text recognition.
    fn read_text(&mut self, _frame: &Frame) -> Result<Vec<TextLine>, ControlError> {
        Err(ControlError::Unsupported(
            "text recognition is not available on this backend".into(),
        ))
    }
    /// Asks a window to close, the way its close button would. Apps may still ask to save.
    fn close_window(&mut self, window: u64) -> Result<(), ControlError>;
    /// Whether the lock screen is up. Input then goes to the lock screen, so the guard
    /// refuses every action until the person unlocks.
    fn locked(&mut self) -> bool {
        false
    }
    /// Flashes each monitor's number on that monitor for `duration`.
    fn identify(&mut self, duration: std::time::Duration) -> Result<(), ControlError> {
        let _ = duration;
        Err(ControlError::Unsupported(
            "showing monitor numbers is only built for Windows so far".into(),
        ))
    }
    /// Starts `program`, a file on this harness, with `args` on the machine this backend
    /// shows, and returns its process id there, which is the `process_id` its windows
    /// carry. A backend for another machine copies the program over first. A backend for
    /// this machine says it is unsupported, and the caller starts the program itself.
    fn launch_program(
        &mut self,
        program: &std::path::Path,
        args: &[String],
    ) -> Result<u32, ControlError> {
        let _ = (program, args);
        Err(ControlError::Unsupported(
            "this backend leaves starting programs to the caller".into(),
        ))
    }
    /// Lets input reach a window of a program `launch_program` started, for a backend
    /// whose machine keeps its own approval. Backends whose approval lives only in the
    /// `Guard` have nothing to do.
    fn approve_launched(&mut self, window: u64) -> Result<(), ControlError> {
        let _ = window;
        Ok(())
    }
    /// Ends a program `launch_program` or `launch_installed` started.
    fn end_program(&mut self, pid: u32) -> Result<(), ControlError> {
        let _ = pid;
        Err(ControlError::Unsupported(
            "this backend starts no programs".into(),
        ))
    }
    /// The installed program, or folder of programs, this backend's machine lets a run
    /// start in place, as the session declared it. `None` when there is none.
    fn installed_target(&self) -> Option<InstalledTarget> {
        None
    }
    /// Starts `path`, a program already installed on the machine this backend shows,
    /// with `args`, and returns its process id there. The machine checks `path` against
    /// the declared `installed_target` itself and refuses anything else.
    fn launch_installed(&mut self, path: &str, args: &[String]) -> Result<u32, ControlError> {
        let _ = (path, args);
        Err(ControlError::Unsupported(
            "this backend starts no installed programs".into(),
        ))
    }
}

/// The program already installed on a paired machine that a run may start in place: the
/// session's target executable, a game folder whose programs it may start, or both.
/// Paths are as that machine names them, such as `C:\Games\Game\game.exe`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstalledTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

impl InstalledTarget {
    /// Whether `path` names the target program or a program inside the game folder.
    /// This only decides where a launch goes; the machine that runs it checks again
    /// against its real files, links resolved.
    pub fn covers(&self, path: &str) -> bool {
        let Some(path) = plain_windows_path(path) else {
            return false;
        };
        let exe = self.exe.as_deref().and_then(plain_windows_path);
        let dir = self.dir.as_deref().and_then(plain_windows_path);
        exe.is_some_and(|e| e == path)
            || dir.is_some_and(|d| {
                path.ends_with(".exe")
                    && path.len() > d.len() + 1
                    && path.starts_with(&d)
                    && path.as_bytes()[d.len()] == b'\\'
            })
    }
}

/// A local absolute Windows path, lowercased with `\` separators and no trailing one, or
/// `None` for a relative, network, device, or `..` path.
fn plain_windows_path(text: &str) -> Option<String> {
    let t = text.trim().replace('/', "\\").to_ascii_lowercase();
    let t = t.trim_end_matches('\\');
    let bytes = t.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if !drive || (bytes.len() > 2 && bytes[2] != b'\\') || t[2..].contains(':') {
        return None;
    }
    if t.split('\\').any(|part| part == ".." || part == ".") || t.contains('\0') {
        return None;
    }
    Some(t.to_string())
}

/// The desktop backend for this platform. On Windows that is the native backend. Other
/// platforms get an error that says desktop control is not built for them yet.
pub fn native_desktop() -> Result<Box<dyn Desktop>, ControlError> {
    #[cfg(windows)]
    {
        Ok(Box::new(windows::WindowsDesktop::new()?))
    }
    #[cfg(not(windows))]
    {
        Err(ControlError::Unsupported(format!(
            "screen capture and desktop control are available on Windows only, and this is {}",
            std::env::consts::OS
        )))
    }
}

/// Finds windows whose title contains `title`, ignoring case.
pub fn find_windows(
    desktop: &mut dyn Desktop,
    title: &str,
) -> Result<Vec<WindowInfo>, ControlError> {
    let needle = title.to_lowercase();
    Ok(desktop
        .windows()?
        .into_iter()
        .filter(|w| w.title.to_lowercase().contains(&needle))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_platform_matches_the_build_target() {
        let p = Platform::current();
        if cfg!(windows) {
            assert_eq!(p, Platform::Windows);
        } else if cfg!(target_os = "linux") {
            assert_eq!(p, Platform::Linux);
        }
    }

    #[test]
    fn actions_describe_themselves_without_typed_text() {
        let typed = Action::TypeText {
            text: "hunter2".into(),
        };
        assert_eq!(typed.describe(), "type 7 characters");
        assert!(typed.uses_keyboard());
        assert!(typed.points().is_empty());
        let click = Action::Click {
            x: 1,
            y: 2,
            button: MouseButton::Left,
            count: 2,
        };
        assert_eq!(click.describe(), "left click at (1, 2) twice");
        assert_eq!(click.points(), vec![(1, 2)]);
        assert_eq!(MouseButton::parse("Right"), Some(MouseButton::Right));
        assert_eq!(MouseButton::parse("thumb"), None);
    }

    #[test]
    fn trees_walk_depth_first() {
        let tree = UiNode {
            role: "window".into(),
            children: vec![
                UiNode {
                    role: "edit".into(),
                    ..UiNode::default()
                },
                UiNode {
                    role: "pane".into(),
                    children: vec![UiNode {
                        role: "button".into(),
                        ..UiNode::default()
                    }],
                    ..UiNode::default()
                },
            ],
            ..UiNode::default()
        };
        let roles: Vec<(usize, &str)> = tree
            .walk()
            .iter()
            .map(|(d, n)| (*d, n.role.as_str()))
            .collect();
        assert_eq!(
            roles,
            vec![(0, "window"), (1, "edit"), (1, "pane"), (2, "button")]
        );
        assert_eq!(tree.count(), 4);
    }

    #[cfg(not(windows))]
    #[test]
    fn other_platforms_say_control_is_not_built() {
        assert!(matches!(
            native_desktop(),
            Err(ControlError::Unsupported(_))
        ));
    }
}
