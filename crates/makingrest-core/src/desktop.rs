//! The desktop tools the model can call, and the session that backs them.
//!
//! A `DesktopSession` wraps a `Guard`, so every capture and action is checked against the
//! windows the person approved. It turns the model's view of the screen into real desktop
//! coordinates: screenshots are shrunk before the model sees them, and the model gives
//! click points in the pixels of the last screenshot, which the session maps back. UI
//! elements read with `ui_tree` get short ids (`e7`) so the model can click an element
//! without working out coordinates at all.
//!
//! After an action the session waits for the screen to stop changing rather than for a
//! fixed time, so a quick click is not padded out and a slow app is still given the time
//! it needs. A whole sequence of actions can go out in one call with `desktop_batch`,
//! which is what makes a multi step task on a window cost one round trip to the model
//! instead of one per click. Once the screen has settled, an action shows the model a
//! fresh screenshot of the window, so acting and looking cost one round trip, not two.
//!
//! Tools: `screenshot`, `ui_tree`, `list_windows`, `click`, `type_text`, `press_key`,
//! `scroll`, `drag`, `hover`, `focus_window`, `wait_for_screen`, `desktop_batch`,
//! `close_window`, `open_browser`, and `open_app`. Mouse and keyboard tools are only
//! offered when control is allowed.
//!
//! Calls are read forgivingly (`desktop_args`): a model that learned computer use on
//! another convention, with `coordinate: [x, y]`, xdotool key names, or a single
//! `computer` tool, is understood instead of being told its call is wrong.
//!
//! A screenshot lists the window's clickable elements with their ids and where they sit
//! in the image, so the model can click by id straight from what it was shown, without
//! reading the tree first.
//!
//! The model reaches the screen through these tools and no other way: a shell command
//! or a script that drives the mouse, the keyboard, or windows is refused before it runs
//! (`drives_the_screen`), because it would act outside the windows the person approved.

use crate::desktop_args;
use makingrest_control::{
    Action, Approval, Capture, CaptureTarget, ControlError, Desktop, Guard, MouseButton, Rect,
    Scope, StopSignal, TreeLimits, UiNode, WindowInfo,
};
use makingrest_models::ToolSpec;
use makingrest_perception::Frame;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

pub const SCREENSHOT_TOOL: &str = "screenshot";
pub const UI_TREE_TOOL: &str = "ui_tree";
pub const LIST_WINDOWS_TOOL: &str = "list_windows";
pub const CLICK_TOOL: &str = "click";
pub const TYPE_TOOL: &str = "type_text";
pub const KEY_TOOL: &str = "press_key";
pub const SCROLL_TOOL: &str = "scroll";
pub const DRAG_TOOL: &str = "drag";
pub const HOVER_TOOL: &str = "hover";
pub const FOCUS_TOOL: &str = "focus_window";
pub const WAIT_TOOL: &str = "wait_for_screen";
pub const BATCH_TOOL: &str = "desktop_batch";
pub const CLOSE_TOOL: &str = "close_window";
pub const BROWSER_TOOL: &str = "open_browser";
pub const APP_TOOL: &str = "open_app";

/// Tools that change the desktop. The rest only look.
pub const ACTION_TOOLS: [&str; 9] = [
    CLICK_TOOL,
    TYPE_TOOL,
    KEY_TOOL,
    SCROLL_TOOL,
    DRAG_TOOL,
    HOVER_TOOL,
    FOCUS_TOOL,
    BATCH_TOOL,
    CLOSE_TOOL,
];
const LOOK_TOOLS: [&str; 6] = [
    SCREENSHOT_TOOL,
    UI_TREE_TOOL,
    LIST_WINDOWS_TOOL,
    WAIT_TOOL,
    BROWSER_TOOL,
    APP_TOOL,
];
/// Tools after which the model is shown the settled window without asking for it.
const LOOK_AFTER: [&str; 9] = [
    CLICK_TOOL,
    TYPE_TOOL,
    KEY_TOOL,
    SCROLL_TOOL,
    DRAG_TOOL,
    HOVER_TOOL,
    FOCUS_TOOL,
    BATCH_TOOL,
    WAIT_TOOL,
];
/// What a model without desktop tools is told, so it does not try to reach the screen
/// some other way.
pub const NO_SCREEN_PROMPT: &str = "Desktop: you have no desktop tools here, because no windows were approved for this run, or because you work side by side with other executors, who get no screen. Never write or run a script or a shell command that moves the mouse, presses keys, finds, focuses, or resizes windows, or captures the screen (pyautogui, pynput, pywinauto, SendKeys, user32 calls such as SetCursorPos or SendInput, AutoHotkey, and the like): the runtime refuses it before it runs. If the work needs the screen, do the rest, and say in your report, or when you finish, which part needs it.";
/// How long `open_app` waits for the program's first window.
const APP_WINDOW_WAIT: Duration = Duration::from_secs(30);

/// Screenshots are shrunk to fit this box before the model sees them. Most models that
/// take images work best at about a megapixel, and text stays readable at this size.
pub const DEFAULT_MAX_IMAGE: (u32, u32) = (1280, 800);
/// Longest an action waits for the screen to stop changing before it gives up waiting.
const SETTLE_MAX: Duration = Duration::from_millis(700);
/// The same for a window that was already moving before the action, such as a game or a
/// video. It will not become still, so waiting only makes what is shown later.
const SETTLE_MOVING: Duration = Duration::from_millis(250);
/// How long before each look at the screen while waiting for it to settle. Two looks in a
/// row have to match, so what an app does within twice this of the input is always seen.
const SETTLE_POLL: Duration = Duration::from_millis(40);
/// Longest UI tree listing shown to the model.
const TREE_CHARS: usize = 12_000;
/// How long `wait_for_screen` waits before giving up, unless the call says otherwise with
/// `timeout_ms`, and the least and most it may say.
const WAIT_FOR_SCREEN: Duration = Duration::from_secs(3);
const WAIT_LIMITS_MS: (i64, i64) = (300, 15_000);
/// How often `wait_for_screen` looks at the screen, which counts as still once it has not
/// changed for one of these.
const WAIT_POLL: Duration = Duration::from_millis(130);
/// How often a starting program is checked for its first window. Listing windows takes
/// about a millisecond, so a short poll costs nothing and the model is told sooner.
const WINDOW_POLL: Duration = Duration::from_millis(40);
/// How long a new browser window may take to settle on its page's title.
const TITLE_SETTLE: Duration = Duration::from_millis(800);
/// How long after clicking a field typing waits for it to take the keyboard focus.
const FOCUS_WAIT: Duration = Duration::from_millis(60);
/// A zoomed screenshot is never smaller than this, so it stays readable.
const MIN_ZOOM: u32 = 96;
/// Most actions one `desktop_batch` call may run.
const BATCH_MAX: usize = 20;
/// Most clickable elements a screenshot lists. The rest are a ui_tree find away.
const LISTED_ELEMENTS: usize = 30;
/// What is read of a window's tree to list its clickable elements with a screenshot.
const LISTING_LIMITS: TreeLimits = TreeLimits {
    max_depth: 14,
    max_nodes: 400,
    max_value_chars: 120,
};
/// Roles a person acts on. A screenshot lists these, and leaves out layout and labels.
const CLICKABLE: [&str; 16] = [
    "button",
    "split button",
    "check box",
    "radio button",
    "combo box",
    "edit",
    "document",
    "hyperlink",
    "list item",
    "menu item",
    "tab item",
    "tree item",
    "slider",
    "spinner",
    "data item",
    "header item",
];

/// Desktop options saved with the run, so a resume gets the same scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopSettings {
    pub scope: Scope,
    #[serde(default = "default_max_image")]
    pub max_image: (u32, u32),
}

fn default_max_image() -> (u32, u32) {
    DEFAULT_MAX_IMAGE
}

impl DesktopSettings {
    pub fn new(scope: Scope) -> Self {
        Self {
            scope,
            max_image: DEFAULT_MAX_IMAGE,
        }
    }
}

/// A screenshot saved to disk, ready to show the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenImage {
    pub path: PathBuf,
    /// `Frame::screen_hash` of what was captured, for stuck detection and memory.
    pub hash: String,
    /// The encoded picture: a JPEG for screenshots, as saved at `path`.
    pub bytes: Vec<u8>,
}

impl ScreenImage {
    pub fn data_url(&self) -> String {
        use base64::Engine;
        let mime = if self.bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            "image/jpeg"
        } else {
            "image/png"
        };
        format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&self.bytes)
        )
    }
}

/// JPEG quality for screenshots: text stays readable, and a 1280 pixel wide screenshot
/// is usually around 100 KB.
const SCREENSHOT_QUALITY: u8 = 80;

/// What a desktop tool hands back.
#[derive(Debug, Clone, PartialEq)]
pub struct DesktopReply {
    pub ok: bool,
    pub content: String,
    pub image: Option<ScreenImage>,
    /// Extra fields for the log, such as `refused` or `stopped`.
    pub extra: Value,
}

impl DesktopReply {
    fn ok(content: impl Into<String>) -> Self {
        Self {
            ok: true,
            content: content.into(),
            image: None,
            extra: json!({}),
        }
    }

    fn error(error: ControlError) -> Self {
        let extra = match &error {
            ControlError::Refused(reason) => json!({"refused": true, "reason": reason}),
            ControlError::Stopped => json!({"stopped": true}),
            _ => json!({}),
        };
        Self {
            ok: false,
            content: error.to_string(),
            image: None,
            extra,
        }
    }

    pub fn refused(&self) -> bool {
        self.extra["refused"] == true
    }

    pub fn stopped(&self) -> bool {
        self.extra["stopped"] == true
    }
}

/// How the last screenshot maps to the desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
struct View {
    window: Option<u64>,
    /// Where the window's own corner was then. It is not the corner of `area` when the
    /// window reaches past the chosen monitor or off the desktop, which the picture is
    /// cut to.
    corner: Option<(i32, i32)>,
    /// The desktop rectangle the screenshot covers.
    area: Rect,
    /// The rectangle the image was cropped to, which is what its pixels refer to. Equal
    /// to `area` unless the model asked for a zoomed region.
    shown: Rect,
    /// Scale from image pixels to desktop pixels.
    scale: f64,
    width: u32,
    height: u32,
}

/// What an element listing was read for. See `DesktopSession::listing`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ListingKey {
    window: u64,
    pixels: u64,
    origin: (i32, i32),
    width: u32,
    height: u32,
}

/// How long a kept element listing is shown again for an unchanged screen. Parts of a
/// window that are scrolled out of sight are in the tree but not the picture, so a
/// listing is not kept for long.
const LISTING_KEPT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone)]
struct Element {
    window: u64,
    bounds: Option<Rect>,
    label: String,
    role: String,
    name: String,
}

/// A frame of the screen and what it shows.
struct Seen {
    capture: Capture,
    /// The window, or None for the whole desktop.
    window: Option<WindowInfo>,
    hash: String,
}

impl Seen {
    fn target(&self) -> Option<u64> {
        self.window.as_ref().map(|w| w.id)
    }

    fn same_as(&self, other: &Seen) -> bool {
        self.hash == other.hash && self.target() == other.target()
    }
}

/// What the screen last looked like, which can stand in for another look at it.
#[derive(Debug, Clone)]
struct Probe {
    /// The window title the probe asked for, or None for the front most approved window.
    title: Option<String>,
    /// The window it was of, or None for the whole desktop.
    target: Option<u64>,
    at: Instant,
    /// None when the window could not be captured.
    hash: Option<String>,
    /// Whether an action has happened since this was taken. A probe taken before an
    /// action must never stand in for one taken after it: that would report "the screen
    /// did not change" when nobody has looked yet.
    stale: bool,
    /// When the tool call that took it returned. The supervisor asks right after a call
    /// what the action did, and once more at the end of the step for stuck detection.
    /// Both are about the screen that call ended on, so each is answered from here once.
    returned: Option<Instant>,
    answers_after: bool,
    answers_stuck: bool,
}

impl Probe {
    fn just_returned(&self) -> bool {
        !self.stale && self.returned.is_some_and(|at| at.elapsed() < STEP_REUSE)
    }
}

/// How long a probe is reused as "the screen has not changed" before the window is
/// captured again. The probes around one action are microseconds apart, so this only
/// ever saves work; anything the model or the person does shows up on the next capture.
const PROBE_REUSE: Duration = Duration::from_millis(120);
/// How long after a tool call returns the screen it ended on still answers the
/// supervisor's probes about that call.
const STEP_REUSE: Duration = Duration::from_secs(1);

/// What desktop calls have spent on looking at the screen.
#[derive(Debug, Clone, Copy, Default)]
struct Spent {
    captures: u32,
    capturing: Duration,
    /// Waiting for the screen to stop changing, the captures that takes included.
    settling: Duration,
}

pub struct DesktopSession {
    guard: Guard,
    settings: DesktopSettings,
    screens: PathBuf,
    workdir: PathBuf,
    images: bool,
    view: Option<View>,
    elements: Vec<Element>,
    /// The last element listing a screenshot showed, with what it was read for: the
    /// window, the exact pixels, where the window was, and the image size. A screenshot
    /// of the same pixels in the same place shows it again without reading the tree.
    listing: Option<(ListingKey, Option<String>, Vec<Element>, Instant)>,
    /// The exact hash of the screenshot being made, for `listing`.
    shot_pixels: u64,
    counter: u32,
    browsers: Vec<(Child, PathBuf)>,
    /// Programs `open_app` started, closed when the session shuts down.
    apps: Vec<Child>,
    last_hash: Option<String>,
    last_file: Option<PathBuf>,
    probe: Option<Probe>,
    /// The frame the current call's wait ended on, for the picture its reply shows. It is
    /// dropped when the call returns: a frame is tens of megabytes.
    settled: Option<Seen>,
    /// A window (None for the whole desktop) that keeps changing with nothing done to it.
    moving: Option<Option<u64>>,
    spent: Spent,
    /// Set while `desktop_batch` runs its steps, so they do not wait for the screen
    /// between each other.
    batching: bool,
}

/// The highest number in `screen-0007.png` style names in a folder, so a resumed run
/// does not write over earlier screenshots.
fn highest_number(dir: &Path) -> u32 {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    let stem = name
                        .strip_suffix(".png")
                        .or_else(|| name.strip_suffix(".jpg"))?;
                    stem.rsplit('-').next()?.parse::<u32>().ok()
                })
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0)
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn int_arg(args: &Value, key: &str) -> Option<i64> {
    args.get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
}

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        parameters: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
    }
}

impl DesktopSession {
    /// `screens` is where screenshots are saved, usually `<run dir>/screens`. `images` says
    /// whether the model takes images; without them screenshots are saved but not shown.
    pub fn new(
        desktop: Box<dyn Desktop>,
        settings: DesktopSettings,
        stop: StopSignal,
        screens: impl Into<PathBuf>,
        workdir: impl Into<PathBuf>,
        images: bool,
    ) -> Self {
        let screens = screens.into();
        Self {
            guard: Guard::new(desktop, settings.scope.clone(), stop),
            settings,
            counter: highest_number(&screens),
            screens,
            workdir: workdir.into(),
            images,
            view: None,
            elements: Vec::new(),
            listing: None,
            shot_pixels: 0,
            browsers: Vec::new(),
            apps: Vec::new(),
            last_hash: None,
            last_file: None,
            probe: None,
            settled: None,
            moving: None,
            spent: Spent::default(),
            batching: false,
        }
    }

    pub fn settings(&self) -> &DesktopSettings {
        &self.settings
    }

    pub fn allow_control(&self) -> bool {
        self.guard.scope().allow_control
    }

    pub fn stop_signal(&self) -> &StopSignal {
        self.guard.stop_signal()
    }

    pub fn backend(&self) -> &str {
        self.guard.backend()
    }

    /// The most recent screen hash the session saw, from a screenshot, a check, or a probe.
    pub fn last_hash(&self) -> Option<&str> {
        self.last_hash.as_deref()
    }

    /// The most recent screenshot or check frame saved to disk.
    pub fn last_file(&self) -> Option<&Path> {
        self.last_file.as_deref()
    }

    /// A paragraph for the system prompt.
    pub fn prompt(&self) -> String {
        let mut text = format!(
            "Desktop: you have desktop tools, and you can see {}.",
            self.guard.scope().describe()
        );
        if self.allow_control() {
            text.push_str(" You may use the mouse and keyboard, but only inside those windows. Actions elsewhere are refused and logged, and the person can stop the run at any time.\n\
                 How to use the screen, in as few calls as you can:\n\
                 - Look: screenshot shows the window and lists its clickable elements with ids and where they are, such as [e7] button \"Save\" at (412, 88).");
            if self.images {
                text.push_str(" After every action you are shown the window again, with that list, once it has settled. So do not take a screenshot after acting: decide from what the action showed you. Give look: false on an action when you do not need to see the result.");
            } else {
                text.push_str(" This model does not take images, so read the list, and after acting call ui_tree or screenshot again to see what happened.");
            }
            text.push_str("\n\
                 - Click: click {\"element\": \"e7\"} is the most reliable. Otherwise click {\"x\": 412, \"y\": 88}, in the pixels of the last full screenshot (not the screen's own pixels). Right and double clicks: {\"button\": \"right\"}, {\"clicks\": 2}.\n\
                 - Type: type_text {\"element\": \"e4\", \"text\": \"hello\"} clicks the field and types into it; without element it types where the focus is. A newline in text presses Enter.\n\
                 - Keys: press_key {\"keys\": \"ctrl+s\"}. Several in order: {\"keys\": \"tab tab enter\"}. The same key again: {\"keys\": \"down\", \"repeat\": 5}.\n\
                 - Several actions you are sure of go in one desktop_batch: {\"actions\": [{\"tool\": \"click\", \"arguments\": {\"element\": \"e4\"}}, {\"tool\": \"type_text\", \"arguments\": {\"text\": \"hi\"}}, {\"tool\": \"press_key\", \"arguments\": {\"keys\": \"enter\"}}]}. Each step waits for the window to settle before the next, so a menu a click opens is there for the next click. That is one call for a whole form instead of one per field.\n\
                 - Small text: screenshot with x, y, width, and height zooms into part of the last screenshot so you can read it. Clicks still use the full screenshot's pixels.\n\
                 - An element the list left out: ui_tree {\"find\": \"Save\"} searches the whole window. Games and apps that draw their own interface have no elements; click them by x and y, or ui_tree reads their text off the screen.\n\
                 - Loading or animating: wait_for_screen returns once the window is still.\n\
                 - A program you built in the working directory, such as a game: open_app {\"path\": \"target/release/game.exe\"} starts it and approves its window. open_browser does the same for a web page.\n\
                 These tools are the only way to the screen. Never write or run a script or a shell command that moves the mouse, presses keys, finds, focuses, or resizes windows, or captures the screen (pyautogui, pynput, pywinauto, SendKeys, user32 calls such as SetCursorPos or SendInput, AutoHotkey, and the like): the runtime refuses it before it runs, and it costs a step.");
        } else {
            text.push_str(" Mouse and keyboard control is off for this run, so you can look but not click or type. screenshot shows a window and lists its elements; screenshot with x, y, width, and height zooms in to read small text; ui_tree {\"find\": \"...\"} searches a window's elements and text; wait_for_screen waits for it to stop changing. open_app starts a program you built in the working directory and open_browser a web page, each with its window approved for this run.\n\
                 These tools are the only way to the screen. Never write or run a script or a shell command that moves the mouse, presses keys, finds, focuses, or resizes windows, or captures the screen (pyautogui, pynput, pywinauto, SendKeys, user32 calls such as SetCursorPos or SendInput, AutoHotkey, and the like): the runtime refuses it before it runs, and it costs a step.");
        }
        match &self.guard.scope().monitor {
            makingrest_control::MonitorChoice::All => {}
            makingrest_control::MonitorChoice::Primary => text.push_str(
                " This run uses the primary monitor only: screenshots of the desktop show that monitor, and actions on other monitors are refused.",
            ),
            makingrest_control::MonitorChoice::Id(_) => text.push_str(
                " This run uses one chosen monitor only: screenshots of the desktop show that monitor, and actions on other monitors are refused.",
            ),
        }
        if !self.images {
            text.push_str(" This model does not take images, so screenshots are saved but not shown to you; the elements they list are.");
        }
        text
    }

    /// Whether screenshots are shown to the model. A planner and its executor share the
    /// session but may be different models, so each run sets this for its own.
    pub fn set_images(&mut self, on: bool) {
        self.images = on;
    }

    pub fn images(&self) -> bool {
        self.images
    }

    /// Whether a tool call is for the desktop, under our names or another convention's.
    pub fn handles(&self, name: &str) -> bool {
        match desktop_args::tool_name(name) {
            Some(tool) => {
                LOOK_TOOLS.contains(&tool) || (self.allow_control() && ACTION_TOOLS.contains(&tool))
            }
            // A single `computer` tool, whose action says what it does.
            None => desktop_args::is_desktop_name(name),
        }
    }

    pub fn is_action(name: &str) -> bool {
        match desktop_args::tool_name(name) {
            Some(tool) => ACTION_TOOLS.contains(&tool),
            None => desktop_args::is_desktop_name(name),
        }
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        let window = json!({"type": "string", "description": "Part of the title of an approved window. Defaults to the front most approved window."});
        let mut specs = vec![
            spec(
                SCREENSHOT_TOOL,
                "Capture an approved window and look at it. The image is shrunk to a size models read well; later click, scroll, and drag coordinates are pixels in this image. Give x, y, width, and height to zoom into part of the last screenshot instead: the full resolution pixels of that part are shown for reading, and click coordinates keep referring to the full screenshot.",
                json!({
                    "window": window,
                    "x": {"type": "integer", "description": "Left edge of the part to zoom into, in the pixels of the last screenshot."},
                    "y": {"type": "integer", "description": "Top edge of the part to zoom into, in the pixels of the last screenshot."},
                    "width": {"type": "integer", "description": "Width of the part to zoom into."},
                    "height": {"type": "integer", "description": "Height of the part to zoom into."}
                }),
                &[],
            ),
            spec(
                UI_TREE_TOOL,
                "Read the accessibility tree of an approved window: buttons, text boxes, menus, and their text and state. Each element gets an id such as e7 that click, type_text, and scroll accept. Use find to list only elements whose name, id, role, or text contains a phrase. Games and other apps that draw their own interface have no tree, so for them the text on screen is read instead and listed as text elements you can click the same way.",
                json!({
                    "window": window,
                    "read_text": {"type": "boolean", "description": "Also read the text drawn on screen, even when the window has a tree. It is read anyway when the tree is nearly empty."},
                    "find": {"type": "string", "description": "Only list elements matching this text, ignoring case."},
                    "max_depth": {"type": "integer", "description": "How deep to read, 1 to 25. Default 12."}
                }),
                &[],
            ),
            spec(
                LIST_WINDOWS_TOOL,
                "List the approved windows that are open, with their size and which one has focus.",
                json!({}),
                &[],
            ),
            spec(
                WAIT_TOOL,
                "Wait until an approved window stops changing, for an app that is loading or animating. It returns as soon as the screen is still, or fails after 15 seconds. Use it instead of guessing how long to wait, then take a screenshot.",
                json!({"window": window}),
                &[],
            ),
            spec(
                BROWSER_TOOL,
                "Open a web page in a new browser window with a clean profile, to look at something you built. Takes an http or https URL, or a file path inside the working directory. The window is approved for this run and closed when the run ends.",
                json!({"url": {"type": "string", "description": "An http(s) URL or a path to an .html file in the working directory."}}),
                &["url"],
            ),
            spec(
                APP_TOOL,
                "Start a program from the working directory, such as a game or an app you built, and approve its window for this run so you can look at it and use it. Use this instead of starting it from the shell, whose windows are not approved. The program is closed when the run ends.",
                json!({
                    "path": {"type": "string", "description": "The program's path inside the working directory, such as target/release/game.exe."},
                    "args": {"type": "array", "items": {"type": "string"}, "description": "Arguments to start it with."}
                }),
                &["path"],
            ),
        ];
        if self.allow_control() {
            let element = json!({"type": "string", "description": "An element id from the last ui_tree, such as e7, or its exact role or name, such as \"Done\". Used instead of x and y."});
            let x = json!({"type": "integer", "description": "Pixels from the left of the last screenshot."});
            let y = json!({"type": "integer", "description": "Pixels from the top of the last screenshot."});
            let look = json!({"type": "boolean", "description": "Whether to be shown a screenshot of the window once the action has settled. Default true."});
            specs.extend([
                spec(
                    CLICK_TOOL,
                    "Click inside an approved window: on an element id from the last screenshot or ui_tree, such as e7, or at x and y in the pixels of the last full screenshot.",
                    json!({
                        "x": x, "y": y, "element": element,
                        "button": {"type": "string", "enum": ["left", "right", "middle"]},
                        "clicks": {"type": "integer", "description": "2 for a double click, 3 for a triple click. Default 1."},
                        "look": look
                    }),
                    &[],
                ),
                spec(
                    TYPE_TOOL,
                    "Type text into an approved window. With element, that element is clicked first so the text goes into it. Newlines press Enter.",
                    json!({"text": {"type": "string"}, "element": element, "window": window, "look": look}),
                    &["text"],
                ),
                spec(
                    KEY_TOOL,
                    "Press a key or a combination in an approved window, such as enter, tab, esc, ctrl+a, ctrl+s, or alt+f4. Several presses in order are separated by spaces, such as \"tab tab enter\". Combinations that switch windows (alt+tab, the Windows key) are refused.",
                    json!({
                        "keys": {"type": "string", "description": "A key, a combination such as ctrl+s, or several separated by spaces."},
                        "repeat": {"type": "integer", "description": "Press them this many times, such as 5 for down five times. Default 1."},
                        "window": window, "look": look
                    }),
                    &["keys"],
                ),
                spec(
                    SCROLL_TOOL,
                    "Scroll with the mouse wheel at a point in the last screenshot or over an element. dy is notches down (negative is up), dx is notches right.",
                    json!({"x": x, "y": y, "element": element, "dy": {"type": "integer"}, "dx": {"type": "integer"}, "look": look}),
                    &[],
                ),
                spec(
                    DRAG_TOOL,
                    "Press the left button at one point of the last screenshot, move to another, and release.",
                    json!({"from_x": {"type": "integer"}, "from_y": {"type": "integer"}, "to_x": {"type": "integer"}, "to_y": {"type": "integer"}, "look": look}),
                    &["from_x", "from_y", "to_x", "to_y"],
                ),
                spec(
                    HOVER_TOOL,
                    "Move the pointer over a point or an element without pressing anything, so a tooltip or a hover menu appears.",
                    json!({"x": x, "y": y, "element": element, "look": look}),
                    &[],
                ),
                spec(
                    BATCH_TOOL,
                    "Run several desktop actions in one call, in order, such as click a field, type, press Tab, type again. Each step waits for the window to settle before the next, so a menu or dialog a step opens is there for the step after it. Each step is checked against the approved windows like any other action, and the batch stops at the first step that fails. It takes up to 20 steps, and you are shown the window once at the end.",
                    json!({
                        "actions": {
                            "type": "array",
                            "description": "The steps, in order.",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "tool": {"type": "string", "enum": ["click", "type_text", "press_key", "scroll", "drag", "hover", "focus_window", "wait_for_screen"]},
                                    "arguments": {"type": "object", "description": "The arguments that tool takes, without its window."}
                                },
                                "required": ["tool", "arguments"],
                                "additionalProperties": false
                            }
                        },
                        "window": window,
                        "look": look
                    }),
                    &["actions"],
                ),
                spec(
                    FOCUS_TOOL,
                    "Bring an approved window to the front and give it keyboard focus, as clicking its title bar would. Use it before press_key when the window may not be in front.",
                    json!({"window": window, "look": look}),
                    &[],
                ),
                spec(
                    CLOSE_TOOL,
                    "Ask an approved window to close, as its close button would. The app may still ask about unsaved work.",
                    json!({"window": window}),
                    &[],
                ),
            ]);
        }
        specs
    }

    /// Runs a desktop tool. Errors come back as a failed reply so the model can adjust.
    pub fn call(&mut self, name: &str, args: &Value) -> DesktopReply {
        let read = match desktop_args::read_call(name, args) {
            Some(Ok(read)) => Some(read),
            Some(Err(why)) => return DesktopReply::error(ControlError::Failed(why)),
            None => None,
        };
        let (name, args): (&str, &Value) = match &read {
            Some((tool, read)) => (tool, read),
            None => (name, args),
        };
        let started = Instant::now();
        let before = self.spent;
        let result = match name {
            SCREENSHOT_TOOL => self.screenshot_tool(args),
            UI_TREE_TOOL => self.ui_tree(args),
            LIST_WINDOWS_TOOL => self.list_windows(),
            WAIT_TOOL => {
                let timeout = int_arg(args, "timeout_ms").map_or(WAIT_FOR_SCREEN, |ms| {
                    Duration::from_millis(ms.clamp(WAIT_LIMITS_MS.0, WAIT_LIMITS_MS.1) as u64)
                });
                self.wait_for_screen(str_arg(args, "window"), timeout, false)
            }
            BROWSER_TOOL => self.open_browser(str_arg(args, "url").unwrap_or("")),
            APP_TOOL => self.open_app(args),
            CLICK_TOOL | TYPE_TOOL | KEY_TOOL | SCROLL_TOOL | DRAG_TOOL | HOVER_TOOL
            | FOCUS_TOOL | BATCH_TOOL | CLOSE_TOOL
                if !self.allow_control() =>
            {
                Err(ControlError::Refused(
                    "desktop control is off for this run. Start it with --allow-control to let the agent use the mouse and keyboard".into(),
                ))
            }
            CLICK_TOOL => self.click(args),
            TYPE_TOOL => self.type_text(args),
            KEY_TOOL => self.press_key(args),
            SCROLL_TOOL => self.scroll(args),
            DRAG_TOOL => self.drag(args),
            HOVER_TOOL => self.hover(args),
            BATCH_TOOL => self.batch(args),
            FOCUS_TOOL => self.focus(str_arg(args, "window")),
            CLOSE_TOOL => self.close(str_arg(args, "window")),
            other => Err(ControlError::NotFound(format!("no desktop tool named `{other}`"))),
        };
        let mut reply = result.unwrap_or_else(DesktopReply::error);
        if reply.ok
            && !self.batching
            && LOOK_AFTER.contains(&name)
            && args.get("look").and_then(Value::as_bool) != Some(false)
        {
            self.look_after(&mut reply);
        }
        if !self.batching {
            self.settled = None;
            if let Some(probe) = self.probe.as_mut().filter(|p| !p.stale) {
                probe.returned.get_or_insert_with(Instant::now);
            }
            if reply.ok {
                self.note_time(&mut reply, started, before);
            }
        }
        reply
    }

    /// Says in the reply's log fields where a call's time went. A failed reply is left as
    /// it is, since callers read its fields to tell the failures apart.
    fn note_time(&self, reply: &mut DesktopReply, started: Instant, before: Spent) {
        let Some(extra) = reply.extra.as_object_mut() else {
            return;
        };
        let ms = |d: Duration| d.as_millis() as u64;
        extra.insert(
            "timing".into(),
            json!({
                "total_ms": ms(started.elapsed()),
                "settle_ms": ms(self.spent.settling - before.settling),
                "capture_ms": ms(self.spent.capturing - before.capturing),
                "captures": self.spent.captures - before.captures,
            }),
        );
    }

    /// Shows the model the settled window after an action, in the same reply, so it does
    /// not spend a round trip asking for a screenshot. The picture is the frame the wait
    /// ended on. Without images, or when the window could not be captured (it closed),
    /// the reply stays as it was.
    fn look_after(&mut self, reply: &mut DesktopReply) {
        if !self.images {
            return;
        }
        let Some(seen) = self.settled.take() else {
            return;
        };
        let Ok(shot) = self.show(seen, None) else {
            return;
        };
        if let Some(at) = reply.content.rfind("Take a screenshot to") {
            reply.content.truncate(at);
        }
        let done = reply.content.trim_end().to_string();
        reply.content = format!("{done}\nThe window now: {}", shot.content);
        reply.image = shot.image;
        if let (Some(into), Some(from)) = (reply.extra.as_object_mut(), shot.extra.as_object()) {
            for (key, value) in from {
                into.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
    }

    /// `screenshot`, with an optional region of the last screenshot to zoom into.
    fn screenshot_tool(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let title = str_arg(args, "window");
        let region = match (
            int_arg(args, "x"),
            int_arg(args, "y"),
            int_arg(args, "width"),
            int_arg(args, "height"),
        ) {
            (Some(x), Some(y), Some(w), Some(h)) if w > 0 && h > 0 => {
                if self.view.is_none() {
                    return Err(ControlError::Failed(
                        "take a screenshot before asking to zoom into part of it".into(),
                    ));
                }
                let (x, y, w, h) = (
                    x.clamp(0, i32::MAX as i64) as i32,
                    y.clamp(0, i32::MAX as i64) as i32,
                    w.clamp(1, i32::MAX as i64) as u32,
                    h.clamp(1, i32::MAX as i64) as u32,
                );
                Some(Rect::new(x, y, w, h))
            }
            (None, None, None, None) => None,
            _ => {
                return Err(ControlError::Failed(
                    "to zoom, give x, y, width, and height in the pixels of the last screenshot"
                        .into(),
                ));
            }
        };
        self.screenshot_of(title, region)
    }

    fn next_path(&mut self, kind: &str) -> PathBuf {
        self.counter += 1;
        self.screens.join(format!("{kind}-{:04}.png", self.counter))
    }

    /// Where the next screenshot shown to the model is saved, as a JPEG.
    fn next_shot_path(&mut self, kind: &str) -> PathBuf {
        self.counter += 1;
        self.screens.join(format!("{kind}-{:04}.jpg", self.counter))
    }

    /// The approved window a tool means: by title, or the front most approved one.
    fn pick(&mut self, title: Option<&str>) -> Result<WindowInfo, ControlError> {
        self.guard.pick_window(title)
    }

    /// Captures what a tool or a check should see: a window by title, the front most
    /// approved window, or the whole desktop when it is approved and no window is named.
    pub fn capture(
        &mut self,
        title: Option<&str>,
    ) -> Result<(Capture, Option<WindowInfo>), ControlError> {
        self.capture_of(title, false)
    }

    /// `capture`, which with `fresh` never answers with a frame kept from a moment ago.
    fn capture_of(
        &mut self,
        title: Option<&str>,
        fresh: bool,
    ) -> Result<(Capture, Option<WindowInfo>), ControlError> {
        if title.is_none() && self.guard.scope().full_desktop() {
            let capture = self.take_frame(&CaptureTarget::Desktop, fresh)?;
            return Ok((capture, None));
        }
        let window = self.pick(title)?;
        let capture = self.take_frame(&CaptureTarget::Window(window.id), fresh)?;
        Ok((capture, Some(window)))
    }

    fn take_frame(&mut self, target: &CaptureTarget, fresh: bool) -> Result<Capture, ControlError> {
        let started = Instant::now();
        let capture = if fresh {
            self.guard.capture_fresh(target)
        } else {
            self.guard.capture(target)
        };
        self.spent.captures += 1;
        self.spent.capturing += started.elapsed();
        capture
    }

    fn see(&mut self, title: Option<&str>, fresh: bool) -> Result<Seen, ControlError> {
        let (capture, window) = self.capture_of(title, fresh)?;
        let hash = capture.frame.screen_hash();
        Ok(Seen {
            capture,
            window,
            hash,
        })
    }

    /// Captures what a zoom should cut its part from: the window the last screenshot
    /// showed, since that is what the region was measured in, even when another approved
    /// window has come to the front since.
    fn capture_again(
        &mut self,
        view: View,
        title: Option<&str>,
    ) -> Result<(Capture, Option<WindowInfo>), ControlError> {
        let Some(id) = view.window else {
            return self.capture(title);
        };
        let window = self
            .guard
            .approved_windows()?
            .into_iter()
            .find(|w| w.id == id)
            .ok_or_else(|| {
                ControlError::NotFound(
                    "the window in the last screenshot is gone. Take a new screenshot first".into(),
                )
            })?;
        if let Some(title) = title
            && !window.title.to_lowercase().contains(&title.to_lowercase())
        {
            return Err(ControlError::Failed(format!(
                "the last screenshot was of \"{}\", not \"{title}\". Take a screenshot of \"{title}\" first, then zoom into it",
                window.title
            )));
        }
        let capture = self.take_frame(&CaptureTarget::Window(id), false)?;
        Ok((capture, Some(window)))
    }

    /// Where a window's corner was when `area` was captured from it.
    fn corner_at_capture(&mut self, window: &WindowInfo, area: Rect) -> (i32, i32) {
        let holds = |b: Rect| b.intersect(&area) == Some(area);
        if holds(window.bounds) {
            return (window.bounds.x, window.bounds.y);
        }
        // It moved between being listed and being captured.
        self.guard
            .approved_windows()
            .ok()
            .and_then(|all| all.into_iter().find(|w| w.id == window.id))
            .filter(|now| holds(now.bounds))
            .map_or((area.x, area.y), |now| (now.bounds.x, now.bounds.y))
    }

    /// Captures for a visual check and saves the full size frame next to the screenshots.
    pub fn capture_for_check(
        &mut self,
        title: Option<&str>,
    ) -> Result<(Frame, PathBuf, String), String> {
        // A check judges what a command or an action just did, so it looks for itself.
        let (capture, window) = self.capture_of(title, true).map_err(|e| e.to_string())?;
        let path = self.next_path("check");
        capture.frame.save(&path).map_err(|e| e.to_string())?;
        self.last_hash = Some(capture.frame.screen_hash());
        self.last_file = Some(path.clone());
        let label = match window {
            Some(w) => format!("window \"{}\"", w.title),
            None => "the desktop".to_string(),
        };
        Ok((capture.frame, path, label))
    }

    /// A quiet look for stuck detection: the screen hash of the front most approved
    /// window, or None when nothing can be captured right now. Right after a tool call
    /// that ended on a look at that window, that look is the answer.
    pub fn probe_hash(&mut self) -> Option<String> {
        if let Some(kept) = self
            .probe
            .as_ref()
            .filter(|p| p.answers_stuck && p.just_returned())
            && let Some(hash) = kept.hash.clone()
        {
            let target = kept.target;
            let same = if self.guard.scope().full_desktop() {
                target.is_none()
            } else {
                target.is_some() && self.pick(None).ok().map(|w| w.id) == target
            };
            if same {
                if let Some(kept) = self.probe.as_mut() {
                    kept.answers_stuck = false;
                }
                self.last_hash = Some(hash.clone());
                return Some(hash);
            }
        }
        let seen = self.see(None, false).ok()?;
        self.note_probe(None, &seen);
        self.last_hash = Some(seen.hash.clone());
        Some(seen.hash)
    }

    /// The hash of the window an action would land on, before or after it runs. A look
    /// taken a moment ago at the same window is reused, and right after an action the one
    /// its wait ended on is, so the probes around an action add one capture to it.
    ///
    /// A probe that was taken before an action is never reused after it: the whole point
    /// of the second probe is to see what the action did.
    pub fn probe_window(&mut self, title: Option<&str>) -> Option<String> {
        if let Some(kept) = self.probe.as_mut()
            && !kept.stale
            && kept.title.as_deref() == title
        {
            if kept.answers_after && kept.just_returned() {
                kept.answers_after = false;
                return kept.hash.clone();
            }
            if kept.hash.is_some() && kept.at.elapsed() < PROBE_REUSE {
                return kept.hash.clone();
            }
        }
        let seen = self.see(title, false).ok()?;
        self.note_probe(title, &seen);
        Some(seen.hash)
    }

    /// Keeps a look that was not part of waiting after an action. When nothing has been
    /// done since the look before it, the two also tell whether the window moves on its
    /// own.
    fn note_probe(&mut self, title: Option<&str>, seen: &Seen) {
        let target = seen.target();
        if let Some(before) = self.probe.as_ref().filter(|p| !p.stale)
            && before.target == target
            && let Some(hash) = &before.hash
        {
            if *hash != seen.hash {
                self.moving = Some(target);
            } else if before.at.elapsed() >= PROBE_REUSE && self.moving == Some(target) {
                self.moving = None;
            }
        }
        self.probe = Some(Probe {
            title: title.map(str::to_string),
            target,
            at: Instant::now(),
            hash: Some(seen.hash.clone()),
            stale: false,
            returned: None,
            answers_after: false,
            answers_stuck: false,
        });
    }

    /// Keeps what a wait ended on, for the reply's picture and the probes after the call.
    /// `last` is None when the window could not be captured.
    fn note_settled(&mut self, title: Option<&str>, last: Option<Seen>, still: bool) {
        if let Some(seen) = &last {
            let target = seen.target();
            if !still {
                self.moving = Some(target);
            } else if self.moving == Some(target) {
                self.moving = None;
            }
        }
        self.probe = Some(Probe {
            title: title.map(str::to_string),
            target: last.as_ref().and_then(Seen::target),
            at: Instant::now(),
            hash: last.as_ref().map(|s| s.hash.clone()),
            stale: false,
            returned: None,
            answers_after: true,
            answers_stuck: last.is_some(),
        });
        self.settled = last;
    }

    /// Marks what was seen so far as out of date, because something is being done to the
    /// screen. The next look captures for real.
    fn invalidate_probe(&mut self) {
        if let Some(kept) = self.probe.as_mut() {
            kept.stale = true;
        }
        self.settled = None;
    }

    /// Sends an action through the guard. What was seen before it is out of date even if
    /// it fails, since part of it may have been done.
    fn act(&mut self, action: &Action, window: Option<u64>) -> Result<(), ControlError> {
        self.invalidate_probe();
        self.guard.perform(action, window)
    }

    /// Whether the current call has already waited for this window, with nothing done to
    /// it since.
    fn is_settled(&self, title: Option<&str>) -> bool {
        self.settled.is_some()
            && self
                .probe
                .as_ref()
                .is_some_and(|p| !p.stale && p.title.as_deref() == title)
    }

    /// Waits for the window an action was aimed at to stop changing. Every look is a real
    /// capture. A window that is already still takes two of them, so a quick click costs
    /// about a tenth of a second, and an app that is still redrawing is given up to
    /// `SETTLE_MAX` to finish. A window that was moving before the action gets
    /// `SETTLE_MOVING`, which is still long enough for frames newer than the action.
    ///
    /// Returns the hash of the settled screen, which is what the caller compares with the
    /// one from before the action, or None when the window cannot be captured. That is
    /// tried twice, since a dialog that closes can leave nothing to capture for a moment.
    fn settle(&mut self, title: Option<&str>) -> Option<String> {
        let start = Instant::now();
        let mut last: Option<Seen> = None;
        let mut looks = 0;
        let mut failed = false;
        let still = loop {
            std::thread::sleep(SETTLE_POLL);
            match self.see(title, true) {
                Ok(seen) => {
                    failed = false;
                    looks += 1;
                    let matched = last.as_ref().is_some_and(|l| l.same_as(&seen));
                    last = Some(seen);
                    if matched {
                        break true;
                    }
                }
                Err(e) => {
                    last = None;
                    if failed || e == ControlError::Stopped {
                        break false;
                    }
                    failed = true;
                }
            }
            let moving = last
                .as_ref()
                .is_some_and(|l| self.moving == Some(l.target()));
            let limit = if moving { SETTLE_MOVING } else { SETTLE_MAX };
            if looks >= 2 && start.elapsed() + SETTLE_POLL > limit {
                break false;
            }
        };
        let hash = last.as_ref().map(|l| l.hash.clone());
        self.note_settled(title, last, still);
        self.spent.settling += start.elapsed();
        hash
    }

    /// Captures a window and shows it to the model. `region` is in the pixels of the last
    /// screenshot, so a model can zoom into a part it wants to read more closely; the
    /// full resolution pixels of that part are shown, and click coordinates keep
    /// referring to the full screenshot.
    fn screenshot_of(
        &mut self,
        title: Option<&str>,
        region: Option<Rect>,
    ) -> Result<DesktopReply, ControlError> {
        let zoom = region.zip(self.view);
        let seen = match zoom {
            Some((_, view)) => {
                let (capture, window) = self.capture_again(view, title)?;
                let hash = capture.frame.screen_hash();
                Seen {
                    capture,
                    window,
                    hash,
                }
            }
            None => {
                let seen = self.see(title, false)?;
                self.note_probe(title, &seen);
                if let Some(probe) = self.probe.as_mut() {
                    probe.answers_stuck = true;
                }
                seen
            }
        };
        self.show(seen, zoom)
    }

    /// `screenshot_of`, for a frame that has been captured already.
    fn show(
        &mut self,
        seen: Seen,
        zoom: Option<(Rect, View)>,
    ) -> Result<DesktopReply, ControlError> {
        let Seen {
            mut capture,
            window,
            hash,
        } = seen;
        let (shown, frame) = match zoom {
            // The capture is not needed after this, so its frame is moved, not copied.
            None => (capture.area, std::mem::take(&mut capture.frame)),
            Some((wanted, view)) => {
                let area = capture.area;
                let part = wanted
                    .intersect(&Rect::new(0, 0, view.width, view.height))
                    .and_then(|inside| {
                        let (x, y) = self.origin_of(view);
                        let full = |v: u32| (v as f64 / view.scale).round();
                        Rect::new(
                            x + full(inside.x as u32) as i32,
                            y + full(inside.y as u32) as i32,
                            (full(inside.width) as u32).max(1),
                            (full(inside.height) as u32).max(1),
                        )
                        .intersect(&area)
                    });
                let Some(part) = part else {
                    return Err(ControlError::Failed(format!(
                        "the region {wanted} is outside the last screenshot"
                    )));
                };
                if part.width < MIN_ZOOM || part.height < MIN_ZOOM {
                    return Err(ControlError::Failed(format!(
                        "the region {wanted} is too small to zoom into. Give a region of at least {MIN_ZOOM}x{MIN_ZOOM} pixels"
                    )));
                }
                let local = Rect::new(part.x - area.x, part.y - area.y, part.width, part.height);
                let piece = capture
                    .frame
                    .crop(local)
                    .map_err(|e| ControlError::Failed(e.to_string()))?;
                (part, piece)
            }
        };
        let (max_w, max_h) = self.settings.max_image;
        let (frame_w, frame_h) = (frame.width, frame.height);
        let (small_w, small_h, scale) = frame.fitted_size(max_w, max_h);
        self.shot_pixels = frame.pixel_key();
        // The picture is shrunk and encoded on another thread while this one reads the
        // window's elements, which is the other slow part of a screenshot.
        let encoding = std::thread::spawn(move || {
            let (small, _) = frame.fit_into(max_w, max_h);
            small.to_jpeg(SCREENSHOT_QUALITY)
        });
        let path = self.next_shot_path("screen");
        let what = match &window {
            Some(w) => format!("window \"{}\"", w.title),
            None => "the desktop".into(),
        };
        let zoomed = shown != capture.area;
        // A zoomed image is for reading. Clicks keep the full screenshot's pixels, so the
        // model never has to remember which image its coordinates belong to.
        let full = if zoomed {
            self.view
        } else {
            let view = View {
                window: window.as_ref().map(|w| w.id),
                corner: window
                    .as_ref()
                    .map(|w| self.corner_at_capture(w, capture.area)),
                area: capture.area,
                shown,
                scale,
                width: small_w,
                height: small_h,
            };
            self.view = Some(view);
            Some(view)
        };
        let size = if scale < 1.0 {
            format!("{small_w}x{small_h} pixels, shrunk from {frame_w}x{frame_h}")
        } else {
            format!("{small_w}x{small_h} pixels")
        };
        let mut content = if zoomed {
            let full = full.expect("a zoom needs a screenshot first");
            let (left, top) = self.view_point(full, shown.x, shown.y).unwrap_or((0, 0));
            let (right, bottom) = self
                .view_point(full, shown.right() - 1, shown.bottom() - 1)
                .unwrap_or((full.width as i64, full.height as i64));
            let per = full.scale / scale;
            format!(
                "Zoomed view of {what}, the part of the last screenshot from ({left}, {top}) to ({right}, {bottom}): {size}. It is for reading: clicks still use the pixels of the full screenshot, which is {}x{}. A point (a, b) in this view is ({left} + a x {per:.3}, {top} + b x {per:.3}) there. Saved as {}.",
                full.width,
                full.height,
                path.display()
            )
        } else {
            format!(
                "Screenshot of {what}: {size}. Click coordinates refer to this image. Saved as {}.",
                path.display()
            )
        };
        if !self.images {
            content.push_str(" This model does not take images, so the picture is not shown. Use the elements below, or ui_tree, to read the window.");
        }
        let mut listing = None;
        if !zoomed && let Some(w) = &window {
            match self.list_clickable(w.id) {
                Ok(list) => listing = list,
                Err(ControlError::Stopped) => return Err(ControlError::Stopped),
                // The picture is still worth showing when the tree cannot be read.
                Err(_) => {}
            }
        }
        let png = encoding
            .join()
            .map_err(|_| ControlError::Failed("encoding the screenshot failed".into()))?
            .map_err(|e| ControlError::Failed(e.to_string()))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| ControlError::Failed(format!("could not save the screenshot: {e}")))?;
        }
        std::fs::write(&path, &png)
            .map_err(|e| ControlError::Failed(format!("could not save the screenshot: {e}")))?;
        self.last_hash = Some(hash.clone());
        self.last_file = Some(path.clone());
        if let Some(list) = listing {
            content.push('\n');
            content.push_str(&list);
        }
        Ok(DesktopReply {
            ok: true,
            content,
            image: self.images.then(|| ScreenImage {
                path: path.clone(),
                hash: hash.clone(),
                bytes: png,
            }),
            extra: json!({
                "screenshot": path.display().to_string(),
                "screen_hash": hash,
                "method": capture.method,
                "area": capture.area,
                "shown": shown,
                "scale": scale,
            }),
        })
    }

    /// Where the area a screenshot covers sits on the desktop now: where it was, plus
    /// however far its window has moved since.
    fn origin_of(&mut self, view: View) -> (i32, i32) {
        let area = view.area;
        if let Some((id, corner)) = view.window.zip(view.corner)
            && let Ok(windows) = self.guard.approved_windows()
            && let Some(now) = windows.into_iter().find(|w| w.id == id)
        {
            return (
                area.x + now.bounds.x - corner.0,
                area.y + now.bounds.y - corner.1,
            );
        }
        (area.x, area.y)
    }

    /// Where a desktop point is in a screenshot's pixels, or None when it is outside it.
    fn view_point(&mut self, view: View, x: i32, y: i32) -> Option<(i64, i64)> {
        let (origin_x, origin_y) = self.origin_of(view);
        let offset = (view.shown.x - view.area.x, view.shown.y - view.area.y);
        let vx = ((x - origin_x - offset.0) as f64 * view.scale).round() as i64;
        let vy = ((y - origin_y - offset.1) as f64 * view.scale).round() as i64;
        (vx >= 0 && vy >= 0 && vx < view.width as i64 && vy < view.height as i64)
            .then_some((vx, vy))
    }

    /// Numbers a window's elements in tree order, which is how `e7` style ids are made.
    /// ui_tree and the screenshot listing both number this way, so an id means the same
    /// element in either while the window has not changed.
    fn index_tree(&mut self, window: u64, tree: &UiNode) {
        self.elements.clear();
        for (_, node) in tree.walk() {
            self.elements.push(Element {
                window,
                bounds: node.bounds,
                label: describe_node(node),
                role: node.role.clone(),
                name: node.name.clone(),
            });
        }
    }

    /// The clickable elements of a window that show in the last screenshot, with their
    /// ids and where they are in it, so the model can act on what it was just shown
    /// without reading the tree first. None for a window with no such elements, such as
    /// a game that draws its own interface.
    fn list_clickable(&mut self, window: u64) -> Result<Option<String>, ControlError> {
        let Some(view) = self.view else {
            return Ok(None);
        };
        let key = ListingKey {
            window,
            pixels: self.shot_pixels,
            origin: self.origin_of(view),
            width: view.width,
            height: view.height,
        };
        if let Some((kept, text, elements, at)) = &self.listing
            && *kept == key
            && at.elapsed() < LISTING_KEPT
        {
            self.elements = elements.clone();
            return Ok(text.clone());
        }
        let text = self.read_clickable(window, view)?;
        self.listing = Some((key, text.clone(), self.elements.clone(), Instant::now()));
        Ok(text)
    }

    /// `list_clickable`, read from the window's tree.
    fn read_clickable(&mut self, window: u64, view: View) -> Result<Option<String>, ControlError> {
        let tree = self.guard.ui_tree(window, LISTING_LIMITS)?;
        self.index_tree(window, &tree);
        let mut lines = Vec::new();
        let mut more = 0usize;
        for (index, (_, node)) in tree.walk().into_iter().enumerate() {
            if !CLICKABLE.contains(&node.role.as_str()) {
                continue;
            }
            let Some(bounds) = node.bounds.filter(|b| !b.is_empty()) else {
                continue;
            };
            let (cx, cy) = bounds.center();
            let Some((x, y)) = self.view_point(view, cx, cy) else {
                continue;
            };
            if lines.len() >= LISTED_ELEMENTS {
                more += 1;
                continue;
            }
            let mut label = describe_node(node);
            if let Some(at) = label.find(" id=") {
                // The automation id is for ui_tree's find; here it is noise.
                let end = label[at + 1..]
                    .find(' ')
                    .map_or(label.len(), |e| at + 1 + e);
                label.replace_range(at..end, "");
            }
            lines.push(format!("[e{}] {label} at ({x}, {y})", index + 1));
        }
        if lines.is_empty() {
            return Ok(None);
        }
        let mut text = format!("Clickable here, by id or by point:\n{}", lines.join("\n"));
        if more > 0 {
            text.push_str(&format!(
                "\n({more} more not listed. ui_tree with find searches them all.)"
            ));
        }
        Ok(Some(text))
    }

    fn list_windows(&mut self) -> Result<DesktopReply, ControlError> {
        let windows = self.guard.approved_windows()?;
        if windows.is_empty() {
            return Ok(DesktopReply::ok(format!(
                "No approved window is open. Approved: {}.",
                self.guard.scope().describe()
            )));
        }
        let lines: Vec<String> = windows
            .iter()
            .map(|w| {
                format!(
                    "- \"{}\" ({}, {}x{}{}{})",
                    w.title,
                    if w.process_name.is_empty() {
                        "unknown app"
                    } else {
                        &w.process_name
                    },
                    w.bounds.width,
                    w.bounds.height,
                    if w.foreground { ", has focus" } else { "" },
                    if w.minimized { ", minimized" } else { "" },
                )
            })
            .collect();
        Ok(DesktopReply::ok(format!(
            "Approved windows:\n{}",
            lines.join("\n")
        )))
    }

    /// Maps a point in the last screenshot to the desktop. When the screenshot was of a
    /// window that has moved since, the point moves with it.
    fn map_point(&mut self, x: i64, y: i64) -> Result<(i32, i32), ControlError> {
        let Some(view) = self.view else {
            return Err(ControlError::Failed(
                "take a screenshot first, so the coordinates have something to refer to, or pass an element id from ui_tree".into(),
            ));
        };
        if x < 0 || y < 0 || x >= view.width as i64 || y >= view.height as i64 {
            // A point inside the window's own size, but past the shrunk image, is most
            // likely in the screen's pixels rather than the screenshot's.
            let full_size = view.scale < 1.0
                && x >= 0
                && y >= 0
                && (x as f64) < view.width as f64 / view.scale
                && (y as f64) < view.height as f64 / view.scale;
            let hint = if full_size {
                format!(
                    ". It looks like a point in the screen's own pixels: the screenshot was shrunk to {:.0}%, so that point is ({}, {}) in it. Give points in the screenshot's pixels, or click an element by id",
                    view.scale * 100.0,
                    (x as f64 * view.scale).round(),
                    (y as f64 * view.scale).round()
                )
            } else {
                ". Give a point inside it, or click an element by id".to_string()
            };
            return Err(ControlError::Refused(format!(
                "({x}, {y}) is outside the last screenshot, which is {}x{} and covers only the approved area{hint}",
                view.width, view.height
            )));
        }
        // The image may show a zoomed part of the window. Its top left sits at an offset
        // inside the window, and that offset moves with the window.
        let (origin_x, origin_y) = self.origin_of(view);
        let offset = (view.shown.x - view.area.x, view.shown.y - view.area.y);
        Ok((
            origin_x + offset.0 + (x as f64 / view.scale).round() as i32,
            origin_y + offset.1 + (y as f64 / view.scale).round() as i32,
        ))
    }

    /// Finds an element from the last ui_tree listing by id (`e7`), or failing that by a
    /// phrase: an exact role or name first, then a name containing the phrase.
    fn element(&self, id: &str) -> Result<&Element, ControlError> {
        let id = id.trim();
        let index = id
            .strip_prefix(['e', 'E'])
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| n.checked_sub(1));
        if let Some(i) = index {
            return self.elements.get(i).ok_or_else(|| {
                ControlError::NotFound(format!(
                    "element `{id}` is not in the last listing, which has {} elements. Take a screenshot or run ui_tree for current ids",
                    self.elements.len()
                ))
            });
        }
        let phrase = id.to_lowercase();
        let on_screen = || self.elements.iter().skip(1).filter(|e| e.bounds.is_some());
        on_screen()
            .find(|e| e.role.eq_ignore_ascii_case(&phrase) || e.name.to_lowercase() == phrase)
            .or_else(|| on_screen().find(|e| e.name.to_lowercase().contains(&phrase)))
            .ok_or_else(|| {
                let names: Vec<String> = on_screen()
                    .filter(|e| !e.name.trim().is_empty())
                    .take(8)
                    .map(|e| format!("\"{}\"", flatten(&e.name, 40)))
                    .collect();
                let listed = if names.is_empty() {
                    String::new()
                } else {
                    format!(" Elements it has include {}.", names.join(", "))
                };
                ControlError::NotFound(format!(
                    "no element in the last listing matches `{id}`.{listed} Use an id such as e7 from the last screenshot, or ui_tree with find"
                ))
            })
    }

    fn element_center(&self, id: &str) -> Result<(i32, i32, u64), ControlError> {
        let e = self.element(id)?;
        let b = e.bounds.ok_or_else(|| {
            ControlError::Failed(format!(
                "element {id} ({}) has no position on screen",
                e.label
            ))
        })?;
        let (x, y) = b.center();
        Ok((x, y, e.window))
    }

    /// The point an action aims at: an element, or x and y in the last screenshot.
    fn target(&mut self, args: &Value) -> Result<(i32, i32), ControlError> {
        if let Some(id) = str_arg(args, "element") {
            let (x, y, _) = self.element_center(id)?;
            return Ok((x, y));
        }
        match (int_arg(args, "x"), int_arg(args, "y")) {
            (Some(x), Some(y)) => self.map_point(x, y),
            _ => Err(ControlError::Failed(
                "give x and y from the last screenshot, or an element id from ui_tree".into(),
            )),
        }
    }

    /// Waits for the screen to settle after an action and reports what it did. Inside a
    /// batch the steps run back to back instead, and the batch settles once at the end.
    fn done(&mut self, what: String, title: Option<&str>) -> DesktopReply {
        if self.batching {
            return DesktopReply::ok(what);
        }
        let settled = self.settle(title);
        if let Some(hash) = &settled {
            self.last_hash = Some(hash.clone());
        }
        DesktopReply::ok(format!("{what}. Take a screenshot to see the result."))
    }

    fn click(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let (x, y) = self.target(args)?;
        let button = match str_arg(args, "button") {
            Some(b) => MouseButton::parse(b)
                .ok_or_else(|| ControlError::Failed(format!("unknown button `{b}`")))?,
            None => MouseButton::Left,
        };
        let count = if args.get("double").and_then(Value::as_bool) == Some(true) {
            2
        } else {
            int_arg(args, "clicks").unwrap_or(1).clamp(1, 3) as u32
        };
        let action = Action::Click {
            x,
            y,
            button,
            count,
        };
        self.act(&action, None)?;
        Ok(self.done(
            format!("Did a {}", action.describe()),
            str_arg(args, "window"),
        ))
    }

    /// Moves the pointer without pressing anything, so a tooltip or a hover menu can
    /// show. It is a pointer action and is checked against the approved windows like a
    /// click is.
    fn hover(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let (x, y) = self.target(args)?;
        self.act(&Action::MouseMove { x, y }, None)?;
        Ok(self.done(
            format!("Moved the pointer to ({x}, {y})"),
            str_arg(args, "window"),
        ))
    }

    /// Brings an approved window to the front and gives it keyboard focus, which is what
    /// a person does by clicking its title bar. Keys then go to it without a click.
    fn focus(&mut self, title: Option<&str>) -> Result<DesktopReply, ControlError> {
        let window = self.pick(title)?;
        self.invalidate_probe();
        self.guard.focus(window.id)?;
        Ok(self.done(format!("Brought \"{}\" to the front", window.title), title))
    }

    /// Waits until the approved window stops changing, then says how long it took. This
    /// is for apps that load or animate: it saves the model from guessing with sleeps and
    /// from reading a half drawn screen.
    ///
    /// Every look is a real capture, and two in a row have to match. A window that cannot
    /// be captured is reported at once, unless `patient`, which is for an app that has
    /// just started and may not have anything to capture yet.
    fn wait_for_screen(
        &mut self,
        title: Option<&str>,
        timeout: Duration,
        patient: bool,
    ) -> Result<DesktopReply, ControlError> {
        let start = Instant::now();
        let waited = self.watch(title, start, timeout, patient);
        self.spent.settling += start.elapsed();
        let still_for = waited?;
        Ok(DesktopReply::ok(format!(
            "The screen stopped changing after {:.1} seconds. It has been still for {}. Take a screenshot to see it.",
            start.elapsed().as_secs_f64(),
            still_for.as_millis()
        )))
    }

    /// The looking part of `wait_for_screen`: how long the screen has been still.
    fn watch(
        &mut self,
        title: Option<&str>,
        start: Instant,
        timeout: Duration,
        patient: bool,
    ) -> Result<Duration, ControlError> {
        let mut last: Option<Seen> = None;
        let mut still_since = start;
        loop {
            let error = match self.see(title, true) {
                Ok(seen) => {
                    if !last.as_ref().is_some_and(|l| l.same_as(&seen)) {
                        still_since = Instant::now();
                    }
                    self.last_hash = Some(seen.hash.clone());
                    last = Some(seen);
                    None
                }
                Err(e) if !patient || e == ControlError::Stopped => return Err(e),
                Err(e) => {
                    last = None;
                    Some(e)
                }
            };
            let still_for = still_since.elapsed();
            if last.is_some() && still_for >= WAIT_POLL {
                self.note_settled(title, last, true);
                return Ok(still_for);
            }
            let left = timeout.saturating_sub(start.elapsed());
            if left.is_zero() {
                self.note_settled(title, last, false);
                return Err(error.unwrap_or_else(|| {
                    ControlError::Timeout(format!(
                        "the screen was still changing after {} seconds. Take a screenshot to see what it shows",
                        timeout.as_secs_f64()
                    ))
                }));
            }
            std::thread::sleep(WAIT_POLL.min(left));
        }
    }

    fn type_text(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let text = args.get("text").and_then(Value::as_str).unwrap_or("");
        if text.is_empty() {
            return Err(ControlError::Failed(
                "type_text needs non empty text".into(),
            ));
        }
        let window = if let Some(id) = str_arg(args, "element") {
            let (x, y, window) = self.element_center(id)?;
            self.act(
                &Action::Click {
                    x,
                    y,
                    button: MouseButton::Left,
                    count: 1,
                },
                None,
            )?;
            std::thread::sleep(FOCUS_WAIT);
            window
        } else {
            self.pick(str_arg(args, "window"))?.id
        };
        let action = Action::TypeText {
            text: text.to_string(),
        };
        self.act(&action, Some(window))?;
        Ok(self.done(
            format!("Typed {} characters", text.chars().count()),
            str_arg(args, "window"),
        ))
    }

    fn press_key(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let keys = str_arg(args, "keys").ok_or_else(|| {
            ControlError::Failed("press_key needs keys, such as \"enter\" or \"ctrl+s\"".into())
        })?;
        let presses = desktop_args::key_presses(keys).map_err(ControlError::Failed)?;
        let repeat = int_arg(args, "repeat").unwrap_or(1).max(1) as usize;
        let total = presses.len() * repeat;
        if total > desktop_args::MAX_PRESSES {
            return Err(ControlError::Failed(format!(
                "that is {total} key presses, and one press_key call makes at most {}",
                desktop_args::MAX_PRESSES
            )));
        }
        let title = str_arg(args, "window");
        let window = self.pick(title)?.id;
        for _ in 0..repeat {
            for combo in &presses {
                self.act(
                    &Action::Key {
                        combo: combo.clone(),
                    },
                    Some(window),
                )?;
            }
        }
        let what = if repeat > 1 {
            format!("Pressed {keys} {repeat} times")
        } else {
            format!("Pressed {keys}")
        };
        Ok(self.done(what, title))
    }

    fn scroll(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let (x, y) = match self.target(args) {
            Ok(p) => p,
            Err(_) if args.get("x").is_none() && args.get("element").is_none() => {
                // No point given: scroll in the middle of the front most approved window,
                // or of the part of it on the chosen monitor.
                let bounds = self.pick(None)?.bounds;
                self.guard
                    .monitor_area()?
                    .and_then(|area| bounds.intersect(&area))
                    .unwrap_or(bounds)
                    .center()
            }
            Err(e) => return Err(e),
        };
        let dy = int_arg(args, "dy").unwrap_or(0).clamp(-50, 50) as i32;
        let dx = int_arg(args, "dx").unwrap_or(0).clamp(-50, 50) as i32;
        if dx == 0 && dy == 0 {
            return Err(ControlError::Failed(
                "scroll needs a non zero dy or dx".into(),
            ));
        }
        let action = Action::Scroll { x, y, dx, dy };
        self.act(&action, None)?;
        Ok(self.done(
            format!("Scrolled {dy} down and {dx} right"),
            str_arg(args, "window"),
        ))
    }

    fn drag(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let get =
            |k| int_arg(args, k).ok_or_else(|| ControlError::Failed(format!("drag needs {k}")));
        let (fx, fy, tx, ty) = (get("from_x")?, get("from_y")?, get("to_x")?, get("to_y")?);
        let (from_x, from_y) = self.map_point(fx, fy)?;
        let (to_x, to_y) = self.map_point(tx, ty)?;
        self.act(
            &Action::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
            },
            None,
        )?;
        Ok(self.done("Dragged".into(), str_arg(args, "window")))
    }

    /// Runs several actions in one call. Each step is checked by the guard exactly as it
    /// would be on its own, so a step that falls outside the approved windows is refused
    /// and the batch stops there. The point of the tool is round trips: a model that
    /// already knows what it is going to do can finish in one step instead of one per
    /// click, and the steps do not wait for the screen between them.
    fn batch(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let steps = args
            .get("actions")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ControlError::Failed(
                    "desktop_batch needs actions: a list of {tool, arguments} steps".into(),
                )
            })?;
        if steps.is_empty() {
            return Err(ControlError::Failed(
                "desktop_batch needs at least one action".into(),
            ));
        }
        if steps.len() > BATCH_MAX {
            return Err(ControlError::Failed(format!(
                "desktop_batch takes at most {BATCH_MAX} actions, and this list has {}",
                steps.len()
            )));
        }
        let mut lines = Vec::with_capacity(steps.len());
        self.batching = true;
        let mut stopped = None;
        for (index, step) in steps.iter().enumerate() {
            let tool = step.get("tool").and_then(Value::as_str).unwrap_or("");
            let arguments = step.get("arguments").unwrap_or(&Value::Null);
            if !matches!(
                tool,
                CLICK_TOOL
                    | TYPE_TOOL
                    | KEY_TOOL
                    | SCROLL_TOOL
                    | DRAG_TOOL
                    | HOVER_TOOL
                    | FOCUS_TOOL
                    | WAIT_TOOL
            ) {
                self.batching = false;
                return Err(ControlError::Failed(format!(
                    "step {} names `{tool}`, which desktop_batch cannot run. It takes click, type_text, press_key, scroll, drag, hover, focus_window, and wait_for_screen",
                    index + 1
                )));
            }
            // The step before may have opened a menu or a dialog; this one should find it.
            let window = str_arg(args, "window");
            if index > 0 && tool != WAIT_TOOL && !self.is_settled(window) {
                self.settle(window);
            }
            let reply = self.call(tool, arguments);
            let what = reply.content.trim_end_matches('.').to_string();
            if !reply.ok {
                lines.push(format!("{}. {} FAILED: {what}", index + 1, tool));
                stopped = Some(reply.extra);
                break;
            }
            lines.push(format!("{}. {}: {what}", index + 1, tool));
        }
        self.batching = false;
        // A last step that was a wait has left the window settled already.
        let window = str_arg(args, "window");
        if !self.is_settled(window)
            && let Some(hash) = self.settle(window)
        {
            self.last_hash = Some(hash);
        }
        if let Some(extra) = stopped {
            return Ok(DesktopReply {
                ok: false,
                content: format!(
                    "Stopped at step {} of {}.\n{}\nFix the cause and carry on from there.",
                    lines.len(),
                    steps.len(),
                    lines.join("\n")
                ),
                image: None,
                extra,
            });
        }
        Ok(DesktopReply::ok(format!(
            "Did {} actions.\n{}\nTake a screenshot to see the result.",
            steps.len(),
            lines.join("\n")
        )))
    }

    fn close(&mut self, title: Option<&str>) -> Result<DesktopReply, ControlError> {
        let window = self.pick(title)?;
        self.invalidate_probe();
        self.guard.close_window(window.id)?;
        Ok(self.done(format!("Asked \"{}\" to close", window.title), title))
    }

    fn ui_tree(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let window = self.pick(str_arg(args, "window"))?;
        let depth = int_arg(args, "max_depth").unwrap_or(12).clamp(1, 25) as usize;
        let limits = TreeLimits {
            max_depth: depth,
            ..TreeLimits::default()
        };
        let tree = self.guard.ui_tree(window.id, limits)?;
        let find = str_arg(args, "find").map(str::to_lowercase);
        self.index_tree(window.id, &tree);
        let mut lines = Vec::new();
        let mut shown = 0usize;
        // Apps that draw their own interface, such as games, expose a window and little
        // else. Their text is read off the screen instead.
        let named = tree
            .walk()
            .into_iter()
            .skip(1)
            .filter(|(_, n)| {
                !n.name.is_empty() || n.value.as_deref().is_some_and(|v| !v.is_empty())
            })
            .count();
        let want_text = args.get("read_text").and_then(Value::as_bool) == Some(true) || named <= 1;
        let mut read = 0usize;
        let mut read_note = None;
        let screen_text = if want_text {
            match self.guard.read_text(window.id) {
                Ok(found) => found,
                Err(ControlError::Stopped) => return Err(ControlError::Stopped),
                Err(e) => {
                    read_note = Some(format!("Text on screen could not be read: {e}"));
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        for (index, (depth, node)) in tree.walk().into_iter().enumerate() {
            let id = index + 1;
            let label = describe_node(node);
            let matches = find.as_ref().is_none_or(|f| {
                [
                    &node.name,
                    &node.automation_id,
                    &node.role,
                    node.value.as_deref().unwrap_or(""),
                ]
                .iter()
                .any(|s| s.to_lowercase().contains(f.as_str()))
            });
            let filler = matches!(node.role.as_str(), "pane" | "group" | "custom")
                && node.name.is_empty()
                && node.value.is_none();
            if !matches || (find.is_none() && filler && depth > 0) {
                continue;
            }
            shown += 1;
            let indent = if find.is_some() {
                String::new()
            } else {
                "  ".repeat(depth)
            };
            lines.push(format!("{indent}[e{id}] {label}"));
        }
        for line in screen_text {
            let id = self.elements.len() + 1;
            let label = format!(
                "text \"{}\" (read off the screen)",
                flatten(&line.text, 120)
            );
            self.elements.push(Element {
                window: window.id,
                bounds: Some(line.bounds),
                label: label.clone(),
                role: "text".into(),
                name: line.text.clone(),
            });
            if find
                .as_ref()
                .is_some_and(|f| !line.text.to_lowercase().contains(f.as_str()))
            {
                continue;
            }
            shown += 1;
            read += 1;
            let indent = if find.is_some() { "" } else { "  " };
            lines.push(format!("{indent}[e{id}] {label}"));
        }
        if want_text && read == 0 && read_note.is_none() && find.is_none() {
            read_note = Some("No text was found on screen. Take a screenshot to see it.".into());
        }
        if let Some(note) = read_note {
            lines.push(note);
        }
        let mut text = format!(
            "UI tree of \"{}\" ({} elements read{}):\n{}",
            window.title,
            tree.count() + read,
            match &find {
                Some(f) => format!(", {shown} match \"{f}\""),
                None => String::new(),
            },
            lines.join("\n")
        );
        if text.chars().count() > TREE_CHARS {
            text = text.chars().take(TREE_CHARS).collect::<String>()
                + "\n[... the rest was left out. Use find to narrow it down.]";
        }
        if lines.is_empty() {
            text.push_str("(nothing matched)");
        }
        Ok(DesktopReply::ok(text))
    }

    fn open_browser(&mut self, url: &str) -> Result<DesktopReply, ControlError> {
        let url = browser_url(url, &self.workdir).map_err(ControlError::Failed)?;
        let profile = self
            .screens
            .with_file_name(format!("browser-profile-{}", self.browsers.len() + 1));
        let child = launch_browser(&url, &profile)?;
        let pid = child.id();
        self.browsers.push((child, profile));
        self.guard.approve(Approval::Process(pid));
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let found = self
                .guard
                .approved_windows()?
                .into_iter()
                .find(|w| w.process_id == pid);
            if let Some(w) = found {
                // The title changes as the page loads; it is read once it has held for a
                // few polls, rather than after a fixed wait.
                let started = Instant::now();
                let mut title = w.title.clone();
                let mut held = 0;
                while started.elapsed() < TITLE_SETTLE && held < 4 {
                    std::thread::sleep(WINDOW_POLL);
                    let now = self
                        .guard
                        .approved_windows()?
                        .into_iter()
                        .find(|x| x.id == w.id)
                        .map_or_else(|| title.clone(), |x| x.title);
                    if now == title && !now.trim().is_empty() {
                        held += 1;
                    } else {
                        held = 0;
                        title = now;
                    }
                }
                return Ok(DesktopReply {
                    ok: true,
                    content: format!(
                        "Opened {url} in a browser window titled \"{title}\". It is approved for this run. Take a screenshot to look at it."
                    ),
                    image: None,
                    extra: json!({"browser_pid": pid, "url": url}),
                });
            }
            if Instant::now() > deadline {
                return Err(ControlError::Failed(
                    "the browser started but no window appeared within 20 seconds".into(),
                ));
            }
            std::thread::sleep(WINDOW_POLL);
        }
    }

    /// Starts a program from the working directory and approves its windows, so the model
    /// can look at and use what it built without approving it by hand. Only programs
    /// inside the working directory may be started this way.
    fn open_app(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let path = app_path(str_arg(args, "path").unwrap_or(""), &self.workdir)
            .map_err(ControlError::Failed)?;
        let arguments: Vec<String> = args
            .get("args")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let folder = path.parent().unwrap_or(&self.workdir).to_path_buf();
        let child = std::process::Command::new(&path)
            .args(&arguments)
            .current_dir(&folder)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| {
                ControlError::Failed(format!("could not start {}: {e}", path.display()))
            })?;
        let pid = child.id();
        self.apps.push(child);
        self.guard.approve(Approval::Process(pid));
        let deadline = Instant::now() + APP_WINDOW_WAIT;
        loop {
            let found = self
                .guard
                .approved_windows()?
                .into_iter()
                .find(|w| w.process_id == pid);
            if let Some(w) = found {
                let title = w.title.clone();
                let mut reply = DesktopReply {
                    ok: true,
                    content: format!(
                        "Started {} and its window \"{title}\" is approved for this run. Name it with window: \"{title}\" in other desktop tools. It is closed when the run ends.",
                        path.display()
                    ),
                    image: None,
                    extra: json!({"app_pid": pid, "app": path.display().to_string()}),
                };
                let _ = self.wait_for_screen(Some(&title), WAIT_FOR_SCREEN, true);
                self.look_after(&mut reply);
                return Ok(reply);
            }
            let exited = self
                .apps
                .last_mut()
                .and_then(|c| c.try_wait().ok().flatten());
            if let Some(status) = exited {
                return Err(ControlError::Failed(format!(
                    "{} exited ({status}) before it showed a window. If it hands off to another program, that program's windows are not approved",
                    path.display()
                )));
            }
            if Instant::now() > deadline {
                return Err(ControlError::Failed(format!(
                    "{} started but showed no window within {} seconds. It keeps running until the run ends",
                    path.display(),
                    APP_WINDOW_WAIT.as_secs()
                )));
            }
            if self.guard.stop_signal().is_stopped() {
                return Err(ControlError::Stopped);
            }
            std::thread::sleep(WINDOW_POLL);
        }
    }

    /// Closes browsers and programs this session started and removes the browsers'
    /// profiles.
    pub fn shutdown(&mut self) {
        for mut child in self.apps.drain(..) {
            makingrest_tools::killtree::kill_tree(&mut child);
            let _ = child.wait();
        }
        for (mut child, profile) in self.browsers.drain(..) {
            let _ = child.kill();
            let _ = child.wait();
            for _ in 0..10 {
                if std::fs::remove_dir_all(&profile).is_ok() || !profile.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        }
    }
}

impl Drop for DesktopSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn describe_node(node: &UiNode) -> String {
    let mut text = node.role.clone();
    if !node.name.is_empty() {
        text.push_str(&format!(" \"{}\"", flatten(&node.name, 80)));
    }
    if node.password {
        text.push_str(" (password field, text not read)");
    } else if let Some(v) = &node.value
        && !v.is_empty()
    {
        text.push_str(&format!(" value=\"{}\"", flatten(v, 200)));
    }
    if let Some(toggle) = &node.toggle {
        text.push_str(&format!(" ({toggle})"));
    }
    if let Some(selected) = node.selected {
        text.push_str(if selected {
            " (selected)"
        } else {
            " (not selected)"
        });
    }
    if let Some(expanded) = node.expanded {
        text.push_str(if expanded {
            " (expanded)"
        } else {
            " (collapsed)"
        });
    }
    if let Some(help) = &node.help {
        text.push_str(&format!(" help=\"{}\"", flatten(help, 120)));
    }
    if !node.automation_id.is_empty() {
        text.push_str(&format!(" id={}", node.automation_id));
    }
    if !node.enabled {
        text.push_str(" (disabled)");
    }
    if node.focused {
        text.push_str(" (focused)");
    }
    if node.bounds.is_none() {
        text.push_str(" (off screen)");
    }
    text
}

fn flatten(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        flat.chars().take(max).collect::<String>() + "..."
    }
}

/// Turns what the model gave into a URL the browser may open: http and https as they
/// are, and paths to files inside the working directory as file URLs.
fn browser_url(given: &str, workdir: &Path) -> Result<String, String> {
    let given = given.trim();
    if given.is_empty() {
        return Err("open_browser needs a url".into());
    }
    let lower = given.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Ok(given.to_string());
    }
    let path_text = given.strip_prefix("file:///").unwrap_or(given);
    let path = makingrest_tools::resolve_in_workdir(workdir, path_text)?;
    if !path.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    let text = path.display().to_string().replace('\\', "/");
    let encoded = text.replace(' ', "%20");
    Ok(if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    })
}

/// The program `open_app` may start: a file inside the working directory, and on
/// Windows an .exe, since a script would start some other program whose windows are not
/// the one approved.
fn app_path(given: &str, workdir: &Path) -> Result<PathBuf, String> {
    let given = given.trim();
    if given.is_empty() {
        return Err("open_app needs the path of a program inside the working directory".into());
    }
    let path = makingrest_tools::resolve_in_workdir(workdir, given)?;
    if !path.is_file() {
        return Err(format!("{} is not a file. Build it first", path.display()));
    }
    if cfg!(windows)
        && !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        return Err(format!(
            "{} is not an .exe. open_app starts programs; to look at a web page use open_browser",
            path.display()
        ));
    }
    Ok(path)
}

/// Names, in lowercase, that only show up in code that drives the screen from outside
/// the desktop tools: input libraries, window and input calls, and automation programs.
const SCREEN_DRIVERS: &[&str] = &[
    "pyautogui",
    "pydirectinput",
    "pynput",
    "pywinauto",
    "pyscreeze",
    "autoit",
    "autohotkey",
    "xdotool",
    "nircmd",
    "robotjs",
    "@nut-tree",
    "sendkeys",
    "appactivate",
    "sendinput",
    "setcursorpos",
    "mouse_event",
    "keybd_event",
    "setforegroundwindow",
    "copyfromscreen",
    "imagegrab",
    "win32gui",
    "uiautomationclient",
    "system.windows.automation",
    "import uiautomation",
    "import keyboard",
    "import mouse",
    "from keyboard import",
    "from mouse import",
    "import mss",
    "from mss import",
];

/// Script files a command may run, by extension. Their text is read for screen drivers.
const SCRIPT_EXTENSIONS: &[&str] = &[
    "py", "pyw", "ps1", "psm1", "js", "mjs", "cjs", "ts", "vbs", "vbe", "wsf", "bat", "cmd", "rb",
    "pl", "sh", "ahk", "au3",
];

/// Largest script read when looking for screen drivers.
const SCRIPT_READ_MAX: u64 = 2 * 1024 * 1024;

/// Whether a shell command drives the screen, by itself or by running a script file in
/// the working directory that does. Returns what gave it away. Writing such code is
/// allowed, since a project may be about it; running it is not, because it acts outside
/// the windows the person approved.
pub fn drives_the_screen(command: &str, workdir: &Path) -> Option<String> {
    if let Some(found) = screen_driver_in(command) {
        return Some(format!("the command uses {found}"));
    }
    for word in command.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | ';' | '&' | '|')
    }) {
        let word = word.trim_start_matches('&').trim();
        let word = word
            .strip_prefix("./")
            .or_else(|| word.strip_prefix(".\\"))
            .unwrap_or(word);
        let Some((_, ext)) = word.rsplit_once('.') else {
            continue;
        };
        let ext = ext.to_ascii_lowercase();
        if !SCRIPT_EXTENSIONS.contains(&ext.as_str()) {
            continue;
        }
        if ext == "ahk" || ext == "au3" {
            return Some(format!("it runs {word}, an automation script"));
        }
        let path = if Path::new(word).is_absolute() {
            PathBuf::from(word)
        } else {
            workdir.join(word)
        };
        let small =
            std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= SCRIPT_READ_MAX);
        if !small {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if let Some(found) = screen_driver_in(&String::from_utf8_lossy(&bytes)) {
            return Some(format!("it runs {word}, which uses {found}"));
        }
    }
    None
}

/// The first screen driver named in some text, matched as a whole word.
fn screen_driver_in(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    SCREEN_DRIVERS.iter().copied().find(|name| {
        lower.match_indices(name).any(|(at, _)| {
            !word(lower[..at].chars().next_back()) && !word(lower[at + name.len()..].chars().next())
        })
    })
}

#[cfg(windows)]
fn launch_browser(url: &str, profile: &Path) -> Result<Child, ControlError> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for var in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(var) {
            let base = PathBuf::from(base);
            candidates.push(base.join(r"Microsoft\Edge\Application\msedge.exe"));
            candidates.push(base.join(r"Google\Chrome\Application\chrome.exe"));
        }
    }
    let exe = candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| {
            ControlError::Unsupported("neither Microsoft Edge nor Google Chrome was found".into())
        })?;
    std::process::Command::new(exe)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-sync",
            "--disable-extensions",
            "--new-window",
            "--window-size=1280,900",
        ])
        .arg(url)
        .spawn()
        .map_err(|e| ControlError::Failed(format!("could not start the browser: {e}")))
}

#[cfg(not(windows))]
fn launch_browser(_url: &str, _profile: &Path) -> Result<Child, ControlError> {
    Err(ControlError::Unsupported(
        "opening a browser window is only built for Windows so far".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use makingrest_control::{FakeDesktop, FakeWindow};

    fn session(control: bool) -> (DesktopSession, FakeDesktop, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDesktop::new(vec![
            FakeWindow::new(1, "MakingRest Helper", Rect::new(100, 100, 400, 300)),
            FakeWindow::new(2, "Mail", Rect::new(600, 100, 400, 300)),
        ]);
        let scope = Scope {
            approvals: vec![Approval::Title("helper".into())],
            allow_control: control,
            ..Default::default()
        };
        let s = DesktopSession::new(
            Box::new(fake.clone()),
            DesktopSettings::new(scope),
            StopSignal::new(),
            dir.path().join("screens"),
            dir.path(),
            true,
        );
        (s, fake, dir)
    }

    #[test]
    fn control_tools_are_offered_only_with_control() {
        let (look, _, _d1) = session(false);
        let names: Vec<String> = look.specs().into_iter().map(|s| s.name).collect();
        assert!(names.contains(&"screenshot".to_string()));
        assert!(names.contains(&"wait_for_screen".to_string()));
        assert!(!names.contains(&"click".to_string()));
        assert!(!names.contains(&"hover".to_string()));
        assert!(!look.handles("click"));
        let (act, _, _d2) = session(true);
        assert!(act.handles("click"));
        assert!(act.handles("hover"));
        assert!(act.handles("focus_window"));
        assert!(act.handles("desktop_batch"));
        assert_eq!(act.specs().len(), 15);
        assert!(look.handles("open_app"));
        assert!(act.prompt().contains("windows titled \"helper\""));
    }

    #[test]
    fn a_batch_runs_its_steps_and_stops_at_the_first_refusal() {
        let (mut s, fake, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        let tree = s.call("ui_tree", &json!({}));
        assert!(tree.ok);
        let all = s.call(
            "desktop_batch",
            &json!({"actions": [
                {"tool": "type_text", "arguments": {"element": "e2", "text": "hello"}},
                {"tool": "press_key", "arguments": {"keys": "ctrl+a"}},
                {"tool": "type_text", "arguments": {"element": "e2", "text": "again"}},
            ]}),
        );
        assert!(all.ok, "{}", all.content);
        assert!(all.content.contains("Did 3 actions"), "{}", all.content);
        assert_eq!(fake.text_of(1), "again");

        // A step outside the approved window is refused, and the steps after it do not run.
        let stopped = s.call(
            "desktop_batch",
            &json!({"actions": [
                {"tool": "click", "arguments": {"x": 5000, "y": 60}},
                {"tool": "type_text", "arguments": {"element": "e2", "text": "never"}},
            ]}),
        );
        assert!(!stopped.ok, "{}", stopped.content);
        assert!(stopped.refused(), "{}", stopped.content);
        assert!(
            stopped.content.contains("Stopped at step 1 of 2"),
            "{}",
            stopped.content
        );
        assert_eq!(fake.text_of(1), "again");
    }

    #[test]
    fn a_batch_takes_only_the_actions_it_can_check() {
        let (mut s, _, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        let wrong_tool = s.call(
            "desktop_batch",
            &json!({"actions": [{"tool": "screenshot", "arguments": {}}]}),
        );
        assert!(!wrong_tool.ok, "{}", wrong_tool.content);
        assert!(
            wrong_tool.content.contains("cannot run"),
            "{}",
            wrong_tool.content
        );
        let empty = s.call("desktop_batch", &json!({"actions": []}));
        assert!(!empty.ok);
        let missing = s.call("desktop_batch", &json!({}));
        assert!(!missing.ok);
        // A list longer than the limit is refused rather than truncated.
        let many: Vec<Value> = (0..30)
            .map(|_| json!({"tool": "hover", "arguments": {"x": 1, "y": 1}}))
            .collect();
        assert!(!s.call("desktop_batch", &json!({"actions": many})).ok);
    }

    #[test]
    fn screenshots_are_saved_and_points_map_back() {
        let (mut s, fake, _dir) = session(true);
        let shot = s.call("screenshot", &json!({}));
        assert!(shot.ok, "{}", shot.content);
        let image = shot.image.expect("an image for the model");
        assert!(image.path.is_file());
        assert!(image.data_url().starts_with("data:image/jpeg;base64,"));
        assert_eq!(image.path.extension().unwrap(), "jpg");
        assert_eq!(shot.extra["scale"], 1.0);
        let click = s.call("click", &json!({"x": 50, "y": 60}));
        assert!(click.ok, "{}", click.content);
        // The pointer is moved there first, so the press is the second action.
        let press = fake
            .actions()
            .into_iter()
            .find(|a| matches!(a, Action::Click { .. }))
            .expect("a click reached the desktop");
        assert!(matches!(press, Action::Click { x: 150, y: 160, .. }));
        let outside = s.call("click", &json!({"x": 5000, "y": 60}));
        assert!(!outside.ok);
    }

    #[test]
    fn a_screenshot_of_an_unchanged_window_lists_its_elements_without_reading_them_again() {
        let (mut s, fake, _dir) = session(true);
        let first = s.call("screenshot", &json!({}));
        assert!(first.ok, "{}", first.content);
        assert_eq!(fake.tree_reads(), 1);
        let again = s.call("screenshot", &json!({}));
        assert_eq!(fake.tree_reads(), 1, "the same pixels in the same place");
        let listed = |c: &str| c.split_once('\n').map(|(_, l)| l.to_string());
        assert_eq!(listed(&first.content), listed(&again.content));
        assert!(s.call("type_text", &json!({"text": "hi"})).ok);
        let changed = s.call("screenshot", &json!({}));
        assert!(changed.ok, "{}", changed.content);
        assert!(
            fake.tree_reads() >= 2,
            "the window changed, so its tree is read again"
        );
        assert!(changed.image.unwrap().path.is_file());
    }

    #[test]
    fn a_zoomed_screenshot_maps_its_points_back() {
        let (mut s, fake, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        // The helper is 400x300 at (100, 100) and shown at scale 1.0, so this asks for
        // its top left quarter at full resolution.
        let zoom = s.call(
            "screenshot",
            &json!({"x": 0, "y": 0, "width": 200, "height": 150}),
        );
        assert!(zoom.ok, "{}", zoom.content);
        assert_eq!(zoom.extra["shown"], json!(Rect::new(100, 100, 200, 150)));
        assert_eq!(zoom.extra["scale"], 1.0);
        // A point in the zoomed image is measured from the zoomed area's corner.
        let click = s.call("click", &json!({"x": 10, "y": 20}));
        assert!(click.ok, "{}", click.content);
        let press = fake
            .actions()
            .into_iter()
            .find(|a| matches!(a, Action::Click { .. }))
            .expect("a click reached the desktop");
        assert!(matches!(press, Action::Click { x: 110, y: 120, .. }));
        // A region outside the window is refused, and a tiny one is too small to be read.
        assert!(
            !s.call(
                "screenshot",
                &json!({"x": 5000, "y": 0, "width": 100, "height": 100})
            )
            .ok
        );
        assert!(
            !s.call(
                "screenshot",
                &json!({"x": 0, "y": 0, "width": 10, "height": 10})
            )
            .ok
        );
        // A partial region is an error rather than a silent full screenshot.
        assert!(!s.call("screenshot", &json!({"x": 0, "y": 0})).ok);
    }

    fn monitor(index: usize, bounds: Rect, scale: f64) -> makingrest_control::Monitor {
        makingrest_control::Monitor {
            index,
            name: format!("M{index}"),
            friendly_name: String::new(),
            id: format!("id-{index}"),
            bounds,
            work_area: bounds,
            scale,
            primary: bounds.x == 0 && bounds.y == 0,
        }
    }

    /// A primary monitor with one at 150 percent to its left and one above it.
    fn on_monitors(
        windows: Vec<FakeWindow>,
        approval: Approval,
        choice: &str,
    ) -> (DesktopSession, FakeDesktop, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDesktop::new(windows);
        fake.set_monitors(vec![
            monitor(0, Rect::new(-2560, -200, 2560, 1440), 1.5),
            monitor(1, Rect::new(0, -1080, 1920, 1080), 1.0),
            monitor(2, Rect::new(0, 0, 1920, 1080), 1.0),
        ]);
        let scope = Scope {
            approvals: vec![approval],
            allow_control: true,
            monitor: makingrest_control::MonitorChoice::parse(choice),
        };
        let s = DesktopSession::new(
            Box::new(fake.clone()),
            DesktopSettings::new(scope),
            StopSignal::new(),
            dir.path().join("screens"),
            dir.path(),
            true,
        );
        (s, fake, dir)
    }

    fn last_click(fake: &FakeDesktop) -> (i32, i32) {
        fake.actions()
            .into_iter()
            .rev()
            .find_map(|a| match a {
                Action::Click { x, y, .. } => Some((x, y)),
                _ => None,
            })
            .expect("a click reached the desktop")
    }

    #[test]
    fn a_window_cut_to_one_monitor_is_clicked_and_zoomed_where_it_was_shown() {
        // The window crosses the primary's left and top edges, so its corner is on neither
        // the picture nor the primary.
        for (choice, area) in [
            ("primary", Rect::new(0, 0, 450, 400)),
            ("0", Rect::new(-150, -100, 150, 500)),
            ("1", Rect::new(0, -100, 450, 100)),
        ] {
            let game = FakeWindow::new(1, "Game", Rect::new(-150, -100, 600, 500));
            let (mut s, fake, _dir) =
                on_monitors(vec![game], Approval::Title("game".into()), choice);
            let shot = s.call("screenshot", &json!({}));
            assert!(shot.ok, "{}", shot.content);
            assert_eq!(shot.extra["area"], json!(area), "{choice}");
            let zoom = s.call(
                "screenshot",
                &json!({"x": 20, "y": 0, "width": 120, "height": 100}),
            );
            assert!(zoom.ok, "{}", zoom.content);
            assert_eq!(
                zoom.extra["shown"],
                json!(Rect::new(area.x + 20, area.y, 120, 100)),
                "{choice}"
            );
            let click = s.call("click", &json!({"x": 30, "y": 40, "look": false}));
            assert!(click.ok, "{choice}: {}", click.content);
            assert_eq!(last_click(&fake), (area.x + 30, area.y + 40), "{choice}");
        }
    }

    #[test]
    fn listed_elements_of_a_cut_window_are_placed_in_the_picture() {
        let game = FakeWindow::new(1, "Game", Rect::new(-150, 100, 600, 400));
        let (cx, cy) = game.close_button().center();
        let (mut s, _, _dir) = on_monitors(vec![game], Approval::Title("game".into()), "primary");
        let shot = s.call("screenshot", &json!({}));
        // The picture starts at (0, 100) on the desktop.
        let at = format!("button \"Done\" at ({cx}, {})", cy - 100);
        assert!(shot.content.contains(&at), "{at}: {}", shot.content);
    }

    #[test]
    fn a_shrunk_screenshot_of_a_left_monitor_maps_back() {
        let (mut s, fake, _dir) = on_monitors(
            vec![FakeWindow::new(
                1,
                "Game",
                Rect::new(-2560, -200, 2560, 1440),
            )],
            Approval::FullDesktop,
            "0",
        );
        let shot = s.call("screenshot", &json!({}));
        assert!(shot.ok, "{}", shot.content);
        assert_eq!(
            shot.extra["area"],
            json!(Rect::new(-2560, -200, 2560, 1440))
        );
        assert_eq!(shot.extra["scale"], 0.5);
        let zoom = s.call(
            "screenshot",
            &json!({"x": 640, "y": 100, "width": 200, "height": 100}),
        );
        assert_eq!(zoom.extra["shown"], json!(Rect::new(-1280, 0, 400, 200)));
        let click = s.call("click", &json!({"x": 100, "y": 50, "look": false}));
        assert!(click.ok, "{}", click.content);
        assert_eq!(last_click(&fake), (-2360, -100));
    }

    #[test]
    fn a_zoom_cuts_from_the_window_the_last_screenshot_showed() {
        // With the full desktop approved, and with another approved window in front.
        for approval in [
            Approval::FullDesktop,
            Approval::ProcessName("fake.exe".into()),
        ] {
            let (mut s, _, _dir) = on_monitors(
                vec![
                    FakeWindow::new(1, "Editor", Rect::new(100, 100, 500, 400)),
                    FakeWindow::new(2, "Game", Rect::new(-900, 300, 500, 400)),
                ],
                approval,
                "all",
            );
            assert!(s.call("screenshot", &json!({"window": "Game"})).ok);
            let part = json!({"x": 50, "y": 60, "width": 200, "height": 100});
            let zoom = s.call("screenshot", &part);
            assert!(zoom.ok, "{}", zoom.content);
            assert_eq!(zoom.extra["shown"], json!(Rect::new(-850, 360, 200, 100)));
            // A region measured in one window says nothing about another.
            let mut other = part.clone();
            other["window"] = json!("Editor");
            let refused = s.call("screenshot", &other);
            assert!(!refused.ok, "{}", refused.content);
            assert!(
                refused.content.contains("was of \"Game\""),
                "{}",
                refused.content
            );
        }
    }

    #[test]
    fn scrolling_without_a_point_stays_on_the_chosen_monitor() {
        // The middle of the whole window is on the left monitor.
        let game = FakeWindow::new(1, "Game", Rect::new(-500, 100, 700, 400));
        let (mut s, fake, _dir) =
            on_monitors(vec![game], Approval::Title("game".into()), "primary");
        let scroll = s.call("scroll", &json!({"dy": 3, "look": false}));
        assert!(scroll.ok, "{}", scroll.content);
        assert!(
            fake.actions()
                .iter()
                .any(|a| matches!(a, Action::Scroll { x: 100, y: 300, .. }))
        );
    }

    #[test]
    fn hover_focus_and_wait_work_without_pressing_anything() {
        let (mut s, fake, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        let hover = s.call("hover", &json!({"x": 10, "y": 10}));
        assert!(hover.ok, "{}", hover.content);
        assert!(
            fake.actions()
                .iter()
                .all(|a| matches!(a, Action::MouseMove { .. })),
            "hover must not press anything"
        );
        let focus = s.call("focus_window", &json!({}));
        assert!(focus.ok, "{}", focus.content);
        // The fake desktop does not animate, so waiting settles at once.
        let wait = s.call("wait_for_screen", &json!({}));
        assert!(wait.ok, "{}", wait.content);
        assert!(wait.content.contains("stopped changing"));
        // Without a screenshot there is nothing for coordinates to refer to.
        let (mut fresh, _, _d) = session(true);
        assert!(!fresh.call("hover", &json!({"x": 1, "y": 1})).ok);
    }

    #[test]
    fn elements_can_be_clicked_and_typed_into() {
        let (mut s, fake, _dir) = session(true);
        let tree = s.call("ui_tree", &json!({"find": "text"}));
        assert!(tree.ok);
        assert!(
            tree.content.contains("[e2] edit \"Text\""),
            "{}",
            tree.content
        );
        let typed = s.call(
            "type_text",
            &json!({"element": "e2", "text": "hello helper"}),
        );
        assert!(typed.ok, "{}", typed.content);
        assert_eq!(fake.text_of(1), "hello helper");
        assert!(!s.call("click", &json!({"element": "e99"})).ok);
        let tree = s.call("ui_tree", &json!({}));
        assert!(tree.content.contains("value=\"hello helper\""));
        // Elements can also be named by role or name.
        let typed = s.call("type_text", &json!({"element": "edit", "text": "!"}));
        assert!(typed.ok, "{}", typed.content);
        assert_eq!(fake.text_of(1), "hello helper!");
        assert!(!s.call("click", &json!({"element": "nothing like this"})).ok);
        assert!(s.call("click", &json!({"element": "done"})).ok);
        assert_eq!(fake.closed(), vec![(1, "hello helper!".to_string())]);
    }

    #[test]
    fn a_game_without_a_tree_is_read_off_the_screen_and_clicked() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = FakeWindow::new(1, "Game", Rect::new(100, 100, 800, 600));
        game.drawn = vec![
            makingrest_control::TextLine {
                text: "Join server".into(),
                bounds: Rect::new(300, 400, 120, 20),
            },
            makingrest_control::TextLine {
                text: "Quit".into(),
                bounds: Rect::new(300, 450, 40, 20),
            },
        ];
        let fake = FakeDesktop::new(vec![game]);
        let scope = Scope {
            approvals: vec![Approval::Title("game".into())],
            allow_control: true,
            ..Default::default()
        };
        let mut s = DesktopSession::new(
            Box::new(fake.clone()),
            DesktopSettings::new(scope),
            StopSignal::new(),
            dir.path().join("screens"),
            dir.path(),
            true,
        );
        let tree = s.call("ui_tree", &json!({}));
        assert!(tree.ok, "{}", tree.content);
        assert!(
            tree.content
                .contains("[e2] text \"Join server\" (read off the screen)"),
            "{}",
            tree.content
        );
        let found = s.call("ui_tree", &json!({"find": "quit"}));
        assert!(
            found.content.contains("[e3] text \"Quit\""),
            "{}",
            found.content
        );
        assert!(!found.content.contains("Join server"));
        let click = s.call("click", &json!({"element": "join server"}));
        assert!(click.ok, "{}", click.content);
        assert!(
            fake.actions()
                .iter()
                .any(|a| matches!(a, Action::Click { x: 360, y: 410, .. })),
            "{:?}",
            fake.actions()
        );
    }

    #[test]
    fn refusals_say_so() {
        let (mut look, _, _d) = session(false);
        let r = look.call("click", &json!({"x": 1, "y": 1}));
        assert!(r.refused());
        let (mut s, fake, _d2) = session(true);
        s.call("screenshot", &json!({}));
        let r = s.call("press_key", &json!({"keys": "win+r"}));
        assert!(r.refused(), "{}", r.content);
        let r = s.call("screenshot", &json!({"window": "mail"}));
        assert!(!r.ok);
        s.stop_signal().request();
        let r = s.call("click", &json!({"x": 10, "y": 10}));
        assert!(r.stopped());
        assert!(fake.actions().is_empty());
    }

    #[test]
    fn browser_urls_stay_in_the_workdir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), "<h1>hi</h1>").unwrap();
        assert_eq!(
            browser_url("https://rest.ac", dir.path()).unwrap(),
            "https://rest.ac"
        );
        let file = browser_url("index.html", dir.path()).unwrap();
        assert!(
            file.starts_with("file://") && file.ends_with("index.html"),
            "{file}"
        );
        assert!(browser_url("../secret.html", dir.path()).is_err());
        assert!(browser_url("missing.html", dir.path()).is_err());
        assert!(browser_url("", dir.path()).is_err());
    }

    #[test]
    fn an_action_shows_the_settled_window_unless_told_not_to() {
        let (mut s, _, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        let click = s.call("click", &json!({"x": 50, "y": 60}));
        assert!(click.ok, "{}", click.content);
        assert!(click.image.is_some(), "an action shows the window after it");
        assert!(
            click
                .content
                .contains("The window now: Screenshot of window"),
            "{}",
            click.content
        );
        assert!(
            !click.content.contains("Take a screenshot"),
            "{}",
            click.content
        );
        assert!(click.extra["screenshot"].is_string());
        let quiet = s.call("click", &json!({"x": 50, "y": 60, "look": false}));
        assert!(quiet.ok && quiet.image.is_none(), "{}", quiet.content);
        // A batch shows the window once, at the end.
        let batch = s.call(
            "desktop_batch",
            &json!({"actions": [
                {"tool": "press_key", "arguments": {"keys": "tab"}},
                {"tool": "press_key", "arguments": {"keys": "tab"}},
            ]}),
        );
        assert!(batch.ok && batch.image.is_some(), "{}", batch.content);
        // A model without images is not sent pictures it cannot read.
        s.set_images(false);
        let blind = s.call("press_key", &json!({"keys": "tab"}));
        assert!(blind.ok && blind.image.is_none(), "{}", blind.content);
        assert!(s.prompt().contains("call ui_tree or screenshot again"));
    }

    #[test]
    fn a_screen_that_never_stops_changing_is_given_up_on_by_the_deadline() {
        let (mut s, fake, _dir) = session(true);
        fake.set_animating(true);
        let started = Instant::now();
        let wait = s.call("wait_for_screen", &json!({"timeout_ms": 500}));
        let took = started.elapsed();
        assert!(!wait.ok, "{}", wait.content);
        assert_eq!(
            wait.content,
            "timed out: the screen was still changing after 0.5 seconds. Take a screenshot to see what it shows"
        );
        assert_eq!(wait.extra, json!({}), "failed replies keep their shape");
        assert!(
            took >= Duration::from_millis(500) && took < Duration::from_millis(1000),
            "{took:?}"
        );
        // Without a timeout of its own it is the default, well short of the 15 seconds
        // it used to be.
        let started = Instant::now();
        assert!(!s.call("wait_for_screen", &json!({})).ok);
        let took = started.elapsed();
        assert!(
            took >= WAIT_FOR_SCREEN && took < WAIT_FOR_SCREEN + Duration::from_secs(1),
            "{took:?}"
        );
    }

    #[test]
    fn a_window_that_cannot_be_captured_is_reported_at_once() {
        let (mut s, fake, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        fake.fail_captures(Some("the screen could not be read"));
        let captures = fake.captures();
        let started = Instant::now();
        let wait = s.call("wait_for_screen", &json!({}));
        let took = started.elapsed();
        assert!(!wait.ok);
        assert!(
            wait.content.contains("the screen could not be read"),
            "{}",
            wait.content
        );
        assert!(took < Duration::from_millis(200), "{took:?}");
        assert_eq!(fake.captures() - captures, 1);
        assert!(
            !s.call("wait_for_screen", &json!({"window": "mail"})).ok,
            "nor is a window that is not approved waited for"
        );
        // An action was still done, so it succeeds, without a picture and without going
        // on trying to take one.
        let captures = fake.captures();
        let click = s.call("click", &json!({"x": 50, "y": 60}));
        assert!(click.ok && click.image.is_none(), "{}", click.content);
        assert_eq!(s.probe_window(None), None);
        assert_eq!(fake.captures() - captures, 2);
    }

    #[test]
    fn a_change_soon_after_a_click_is_in_the_picture_it_returns() {
        let (mut s, fake, _dir) = session(true);
        // A backend that would answer from a kept frame for longer than settling takes.
        fake.keep_frames(Duration::from_secs(5));
        let before = s.call("screenshot", &json!({})).image.unwrap();
        fake.change_after_click(Duration::from_millis(50));
        let click = s.call("click", &json!({"x": 50, "y": 60}));
        assert!(click.ok, "{}", click.content);
        let shown = click.image.unwrap();
        assert_ne!(shown.hash, before.hash);
        std::thread::sleep(Duration::from_millis(50));
        fake.keep_frames(Duration::ZERO);
        let later = s.call("screenshot", &json!({})).image.unwrap();
        assert_eq!(shown.bytes, later.bytes, "the picture shows the end result");
    }

    #[test]
    fn a_click_on_a_still_window_and_the_probes_around_it_take_three_captures() {
        let (mut s, fake, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        std::thread::sleep(PROBE_REUSE);
        let captures = fake.captures();
        // What the supervisor does around an action, and at the end of the step.
        let before = s.probe_window(None);
        let click = s.call("click", &json!({"x": 50, "y": 60}));
        let after = s.probe_window(None);
        let stuck = s.probe_hash();
        assert!(click.ok && click.image.is_some(), "{}", click.content);
        assert_eq!(fake.captures() - captures, 3);
        assert_eq!(click.extra["timing"]["captures"], 2);
        assert!(click.extra["timing"]["settle_ms"].as_u64() >= Some(80));
        assert!(before.is_some() && before == after && after == stuck);
        // The step is over, so the next look is a new one.
        std::thread::sleep(PROBE_REUSE);
        assert!(s.probe_hash().is_some());
        assert_eq!(fake.captures() - captures, 4);
        // What was seen before an action never answers for after it, even when the
        // action failed on the way.
        s.act(
            &Action::Key {
                combo: "win+r".into(),
            },
            None,
        )
        .unwrap_err();
        assert!(s.probe_hash().is_some());
        assert_eq!(fake.captures() - captures, 5);
        // A batch that ends with a wait does not wait again after it.
        let captures = fake.captures();
        let batch = s.call(
            "desktop_batch",
            &json!({"actions": [
                {"tool": "press_key", "arguments": {"keys": "tab"}},
                {"tool": "wait_for_screen", "arguments": {}},
            ]}),
        );
        assert!(batch.ok && batch.image.is_some(), "{}", batch.content);
        assert_eq!(fake.captures() - captures, 2);
    }

    #[test]
    fn a_window_that_was_already_moving_is_not_waited_for_as_long() {
        let (mut s, fake, _dir) = session(true);
        fake.set_animating(true);
        assert!(s.call("screenshot", &json!({})).ok);
        std::thread::sleep(PROBE_REUSE);
        // The window changed between the screenshot and the look before the click.
        assert!(s.probe_window(None).is_some());
        let captures = fake.captures();
        let started = Instant::now();
        assert!(s.settle(None).is_some());
        let took = started.elapsed();
        assert!(took < Duration::from_millis(400), "{took:?}");
        assert!(
            fake.captures() - captures >= 2,
            "frames newer than the action"
        );
        // Once it is still it is waited for as usual again.
        fake.set_animating(false);
        assert!(s.settle(None).is_some());
        assert_eq!(s.moving, None);
        fake.set_animating(true);
        let started = Instant::now();
        assert!(s.settle(None).is_some());
        let took = started.elapsed();
        assert!(
            took > Duration::from_millis(500) && took < Duration::from_millis(1000),
            "{took:?}"
        );
    }

    #[test]
    fn scripts_that_drive_the_screen_are_recognised() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path();
        assert!(
            drives_the_screen(
                "python -c \"import pyautogui; pyautogui.click(5, 5)\"",
                work
            )
            .is_some()
        );
        assert!(drives_the_screen("Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.SendKeys]::SendWait('hi')", work).is_some());
        assert!(
            drives_the_screen(
                "(New-Object -ComObject WScript.Shell).AppActivate('Notepad')",
                work
            )
            .is_some()
        );
        assert!(drives_the_screen("pip install pynput", work).is_some());
        assert!(drives_the_screen("AutoHotkey.exe go.ahk", work).is_some());
        std::fs::write(
            work.join("helper.py"),
            "import time\nimport keyboard\nkeyboard.write('x')\n",
        )
        .unwrap();
        std::fs::write(work.join("click.ps1"), "$sig = '[DllImport(\"user32.dll\")] public static extern bool SetCursorPos(int x, int y);'\n").unwrap();
        std::fs::write(
            work.join("build.py"),
            "import subprocess\nsubprocess.run(['cargo', 'build'])\n",
        )
        .unwrap();
        let why = drives_the_screen("python helper.py --fast", work).expect("helper.py types keys");
        assert!(
            why.contains("helper.py") && why.contains("import keyboard"),
            "{why}"
        );
        assert!(drives_the_screen("powershell -File .\\click.ps1", work).is_some());
        assert!(drives_the_screen("& ./click.ps1", work).is_some());
        // Ordinary work, and names that only contain a driver's name, pass.
        assert!(drives_the_screen("python build.py", work).is_none());
        assert!(drives_the_screen("cargo test -p makingrest-control", work).is_none());
        assert!(drives_the_screen("python -c \"import keyboard_layout\"", work).is_none());
        assert!(drives_the_screen("python missing.py", work).is_none());
        assert!(drives_the_screen("Start-Process notepad", work).is_none());
    }

    #[test]
    fn open_app_starts_only_programs_in_the_workdir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), "hi").unwrap();
        assert!(app_path("", dir.path()).is_err());
        assert!(
            app_path("missing.exe", dir.path())
                .unwrap_err()
                .contains("not a file")
        );
        assert!(app_path("../outside.exe", dir.path()).is_err());
        if cfg!(windows) {
            assert!(
                app_path("notes.txt", dir.path())
                    .unwrap_err()
                    .contains("not an .exe")
            );
            std::fs::write(dir.path().join("game.exe"), "MZ").unwrap();
            assert!(app_path("game.exe", dir.path()).is_ok());
        }
        // A missing program is an error the model can act on, not a crash.
        let (mut s, _, _d) = session(false);
        let r = s.call("open_app", &json!({"path": "nothing.exe"}));
        assert!(!r.ok, "{}", r.content);
    }

    fn keys_pressed(fake: &FakeDesktop) -> Vec<String> {
        fake.actions()
            .into_iter()
            .filter_map(|a| match a {
                Action::Key { combo } => Some(combo),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_screenshot_lists_what_can_be_clicked_and_its_ids_work_at_once() {
        let (mut s, fake, _dir) = session(true);
        let shot = s.call("screenshot", &json!({}));
        assert!(shot.ok, "{}", shot.content);
        // The Done button is at (410, 360) and 80x30 on the desktop, in a window whose
        // corner is at (100, 100) and which is shown at full size.
        assert!(
            shot.content.contains("Clickable here, by id or by point:"),
            "{}",
            shot.content
        );
        assert!(
            shot.content.contains("[e3] button \"Done\" at (350, 275)"),
            "{}",
            shot.content
        );
        assert!(
            shot.content.contains("[e2] edit \"Text\""),
            "{}",
            shot.content
        );
        assert!(!shot.content.contains("id=done"), "{}", shot.content);
        // No ui_tree first: the id from the screenshot is enough.
        let typed = s.call("type_text", &json!({"element": "e2", "text": "hi"}));
        assert!(typed.ok, "{}", typed.content);
        assert_eq!(fake.text_of(1), "hi");
        // The window shown after the action lists them again.
        assert!(
            typed.content.contains("Clickable here"),
            "{}",
            typed.content
        );
        // ui_tree numbers the elements the same way.
        let tree = s.call("ui_tree", &json!({"find": "done"}));
        assert!(
            tree.content.contains("[e3] button \"Done\""),
            "{}",
            tree.content
        );
        // An id that is not there says what is.
        let missing = s.call("click", &json!({"element": "Save"}));
        assert!(!missing.ok);
        assert!(missing.content.contains("\"Done\""), "{}", missing.content);
    }

    #[test]
    fn a_zoom_is_for_reading_and_clicks_keep_the_full_screenshot() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDesktop::new(vec![FakeWindow::new(
            1,
            "MakingRest Helper",
            Rect::new(100, 100, 400, 300),
        )]);
        let scope = Scope {
            approvals: vec![Approval::Title("helper".into())],
            allow_control: true,
            ..Default::default()
        };
        let mut settings = DesktopSettings::new(scope);
        settings.max_image = (200, 150);
        let mut s = DesktopSession::new(
            Box::new(fake.clone()),
            settings,
            StopSignal::new(),
            dir.path().join("screens"),
            dir.path(),
            true,
        );
        let shot = s.call("screenshot", &json!({}));
        assert!(
            shot.content.contains("200x150 pixels, shrunk from 400x300"),
            "{}",
            shot.content
        );
        let zoom = s.call(
            "screenshot",
            &json!({"x": 0, "y": 0, "width": 100, "height": 75}),
        );
        assert!(zoom.ok, "{}", zoom.content);
        assert!(
            zoom.content
                .contains("clicks still use the pixels of the full screenshot, which is 200x150"),
            "{}",
            zoom.content
        );
        assert!(
            zoom.content.contains("(0 + a x 0.500, 0 + b x 0.500)"),
            "{}",
            zoom.content
        );
        // (50, 40) in the half size screenshot is (100, 80) into the window.
        let click = s.call("click", &json!({"x": 50, "y": 40, "look": false}));
        assert!(click.ok, "{}", click.content);
        let last = fake
            .actions()
            .into_iter()
            .rev()
            .find(|a| matches!(a, Action::Click { .. }));
        assert!(
            matches!(last, Some(Action::Click { x: 200, y: 180, .. })),
            "{last:?}"
        );
        // A point in the screen's own pixels is caught and explained, not clicked.
        let wrong = s.call("click", &json!({"x": 350, "y": 250}));
        assert!(!wrong.ok);
        assert!(
            wrong
                .content
                .contains("shrunk to 50%, so that point is (175, 125)"),
            "{}",
            wrong.content
        );
    }

    #[test]
    fn keys_go_in_order_and_other_conventions_are_understood() {
        let (mut s, fake, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        let keys = s.call(
            "press_key",
            &json!({"keys": "tab tab enter", "look": false}),
        );
        assert!(keys.ok, "{}", keys.content);
        assert_eq!(keys_pressed(&fake), vec!["tab", "tab", "enter"]);
        let downs = s.call(
            "press_key",
            &json!({"keys": "down", "repeat": 3, "look": false}),
        );
        assert!(downs.ok, "{}", downs.content);
        assert_eq!(keys_pressed(&fake).len(), 6);
        // A typo anywhere presses nothing, and so does a runaway repeat.
        assert!(!s.call("press_key", &json!({"keys": "tab banana"})).ok);
        assert!(
            !s.call("press_key", &json!({"keys": "down", "repeat": 51}))
                .ok
        );
        assert_eq!(keys_pressed(&fake).len(), 6);

        // The single tool convention, and names from it, reach the same actions.
        assert!(s.handles("computer") && s.handles("left_click") && s.handles("double_click"));
        assert!(DesktopSession::is_action("left_click"));
        assert!(!DesktopSession::is_action("take_screenshot"));
        let click = s.call(
            "computer",
            &json!({"action": "left_click", "coordinate": [50, 60], "look": false}),
        );
        assert!(click.ok, "{}", click.content);
        let key = s.call(
            "computer",
            &json!({"action": "key", "text": "Return", "look": false}),
        );
        assert!(key.ok, "{}", key.content);
        assert_eq!(
            keys_pressed(&fake).last().map(String::as_str),
            Some("Return")
        );
        let wrong = s.call("computer", &json!({"action": "dance"}));
        assert!(
            !wrong.ok && wrong.content.contains("not a desktop action"),
            "{}",
            wrong.content
        );

        // Batch steps written flat, with waits and focus between them.
        let batch = s.call(
            "desktop_batch",
            &json!({"actions": [
                {"action": "left_click", "coordinate": [50, 60]},
                {"type": "focus_window"},
                {"action": "type", "text": "abc"},
                {"tool": "wait_for_screen", "arguments": {}},
            ]}),
        );
        assert!(batch.ok, "{}", batch.content);
        assert!(batch.content.contains("Did 4 actions"), "{}", batch.content);
    }
}
