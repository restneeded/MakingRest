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
//! Tools: `screenshot`, `record_screen`, `ui_tree`, `list_windows`, `click`, `type_text`,
//! `press_key`, `scroll`, `drag`, `hover`, `focus_window`, `wait_for_screen`,
//! `desktop_batch`, `close_window`, `open_browser`, and `open_app`. Mouse and keyboard
//! tools are only offered when control is allowed.
//!
//! Calls are read forgivingly (`desktop_args`): a model that learned computer use on
//! another convention, with `coordinate: [x, y]`, xdotool key names, or a single
//! `computer` tool, is understood instead of being told its call is wrong.
//!
//! Waiting happens here too, not in the model: `wait_for_screen` waits for a window to
//! become still, or for a text, an element, or a change in a part of it, and it works as
//! a batch step. An action can also show just a part of the window afterwards (`zoom`).
//!
//! Text a window draws itself is read off a picture of it, which is slow, so only what is
//! needed is read: the part a call names, or the rows that changed since the last read.
//!
//! A window is named by part of its title or by the exact id `list_windows` gives it. A
//! title that fits several windows is an error rather than a guess.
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
    Action, Approval, Capture, CaptureTarget, ControlError, Desktop, Guard, InstalledTarget,
    MouseButton, Rect, Scope, StopSignal, TextLine, TreeLimits, UiNode, WindowInfo,
};
use makingrest_models::ToolSpec;
use makingrest_perception::{Cells, Frame, pixel_diff};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

pub const SCREENSHOT_TOOL: &str = "screenshot";
pub const RECORD_TOOL: &str = "record_screen";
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
const LOOK_TOOLS: [&str; 7] = [
    SCREENSHOT_TOOL,
    RECORD_TOOL,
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
/// What the system prompt says of `record_screen`, for a model that takes images.
const RECORD_PROMPT: &str = " For changes that a still image misses, record_screen shows four timed frames of the window in one picture.";
/// What a paired session whose overlay is drawn on this machine adds of `record_screen`.
const OVERLAY_HERE_PROMPT: &str = " This is a DMA run: the overlay is drawn on this machine, not on the paired game machine. record_screen records the overlay here by default, and only that recording is evidence of live visual tracking; record_screen {\"screen\": \"game\"} records the paired game machine, for the game alone. Screenshots, clicks, and ui_tree stay on the paired game machine.";
/// How long `open_app` waits for the program's first window.
const APP_WINDOW_WAIT: Duration = Duration::from_secs(30);

/// Screenshots are shrunk to fit this box before the model sees them. Most models that
/// take images work best at about a megapixel, and text stays readable at this size.
pub const DEFAULT_MAX_IMAGE: (u32, u32) = (1280, 800);
/// How many frames `record_screen` takes, two to a row, and how long after one the next
/// is due.
const RECORD_FRAMES: u32 = 4;
const RECORD_EVERY: Duration = Duration::from_millis(250);
/// Which machine a recording was made on, as its result says under `machine`, and, in a
/// DMA run whose overlay is drawn on this machine, under `overlay_machine`.
pub const LOCAL: &str = "local";
pub const PAIRED: &str = "paired";

/// Keeps a recording of the wrong machine from proving timed visual tracking: in a
/// session whose overlay is drawn on another machine than the one recorded, such as the
/// paired game machine in a DMA run, its frame times are dropped, so the finish audit
/// takes it for a plain look at the screen. `data` is a `record_screen` result. Says
/// whether it dropped them.
pub fn drop_off_machine_timing(data: &mut Value) -> bool {
    let (Some(machine), Some(overlay)) =
        (data["machine"].as_str(), data["overlay_machine"].as_str())
    else {
        return false;
    };
    if machine == overlay {
        return false;
    }
    data.as_object_mut()
        .is_some_and(|d| d.remove("frames_at_ms").is_some())
}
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
/// The same when it waits for a text, an element, or a change, which take as long as the
/// app does.
const WAIT_FOR_CONDITION: Duration = Duration::from_secs(10);
/// How long a window whose pixels have not changed goes without being read again while
/// waiting for a text or an element. Reading one costs far more than looking at it.
const WAIT_REREAD: Duration = Duration::from_secs(1);
/// How far a color has to move, and how many of the screenshot's pixels have to, for a
/// region to count as changed. One digit is about forty pixels, a blinking caret fewer
/// than twenty.
const REGION_TOLERANCE: u8 = 16;
const REGION_PIXELS: f64 = 20.0;
/// Rows of pixels compared at a time to find what changed since text was last read.
const TEXT_ROWS: usize = 16;
/// How much room is left around a part that text is read from, since text at the very edge
/// of a picture is recognized badly, and the least width and height of such a part.
const TEXT_MARGIN: i32 = 24;
const TEXT_LEAST: i32 = 64;
/// How often `wait_for_screen` looks at the screen, which counts as still once it has not
/// changed for one of these.
const WAIT_POLL: Duration = Duration::from_millis(130);

/// Longest the elements of a window are read for the picture that comes with a wait that
/// timed out, when the wait has not read them itself.
const LATE_LISTING: Duration = Duration::from_millis(150);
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
    /// Use this machine's screen even when the run's target is behind the paired DMA
    /// agent, which otherwise gets the paired machine's screen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
}

fn default_max_image() -> (u32, u32) {
    DEFAULT_MAX_IMAGE
}

impl DesktopSettings {
    pub fn new(scope: Scope) -> Self {
        Self {
            scope,
            max_image: DEFAULT_MAX_IMAGE,
            local: false,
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

/// Comes between a failed call's error and the window it is shown with. The error itself
/// stays word for word what it is without a picture.
const LAST_CAPTURED: &str =
    "\nThe window when last captured, so you need no screenshot to see it now:";

/// The error in a failed call's reply, without the window shown after it. What memory
/// keeps of a failure must not depend on what was on the screen.
pub fn error_part(content: &str) -> &str {
    content
        .split_once(LAST_CAPTURED)
        .map_or(content, |(error, _)| error)
}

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

/// Which window a call is about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Which {
    /// The front most approved window, or the whole desktop where that is approved.
    #[default]
    Front,
    /// The one window whose title contains this.
    Title(String),
    /// Exactly this window.
    Id(u64),
}

impl Which {
    fn titled(title: Option<&str>) -> Self {
        title.map_or(Which::Front, |t| Which::Title(t.to_string()))
    }

    /// The window a call's arguments name. An id wins over a title.
    fn of(args: &Value) -> Result<Self, ControlError> {
        let id = match args.get("window_id") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_u64()
                    .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                    .ok_or_else(|| {
                        ControlError::Failed(format!(
                            "window_id has to be a number from list_windows, not {v}"
                        ))
                    })?,
            ),
        };
        // No window has the id 0. It is what a model fills an unused field with.
        Ok(match id.filter(|id| *id != 0) {
            Some(id) => Which::Id(id),
            None => Self::titled(str_arg(args, "window")),
        })
    }
}

/// What `wait_for_screen` waits for when it is more than a still window. A text and an
/// element are each enough. A region is where to look for them, or by itself what has to
/// change.
struct Until {
    /// In lower case, with single spaces.
    text: Option<String>,
    element: Option<String>,
    /// In the pixels of the last full screenshot, with where that was taken.
    region: Option<(Rect, View)>,
}

/// The text last read off a window, so the next read takes only the rows that changed.
struct ScreenText {
    window: u64,
    area: Rect,
    /// A key for every `TEXT_ROWS` rows of the capture it was read from.
    rows: Vec<u64>,
    /// With bounds on the desktop.
    lines: Vec<TextLine>,
    /// What the last read of only some rows gave, or None after a read of the whole
    /// window. The places recognition gives can be some way off, so a line kept from
    /// before may be of rows that did change. What is found only in such a line is read
    /// once more before it is relied on.
    pieced: Option<Vec<TextLine>>,
}

impl ScreenText {
    /// The parts to read again for a capture whose rows are `now`, as top and bottom on
    /// the desktop, after dropping the lines on rows that changed. Parts run the full
    /// width of the window, so no line is cut across. None when most of it changed.
    fn stale_parts(&mut self, now: &[u64]) -> Option<Vec<(i32, i32)>> {
        let mut parts: Vec<(i32, i32)> = Vec::new();
        for (i, (before, now)) in self.rows.iter().zip(now).enumerate() {
            if before == now {
                continue;
            }
            let top = self.area.y + (i * TEXT_ROWS) as i32;
            let bottom = top + TEXT_ROWS as i32;
            // A line that changed in part is read again as a whole.
            let (mut from, mut to) = (top, bottom);
            self.lines.retain(|line| {
                let touched = line.bounds.y < bottom && line.bounds.bottom() > top;
                if touched {
                    from = from.min(line.bounds.y);
                    to = to.max(line.bounds.bottom());
                }
                !touched
            });
            let (from, to) = (from - TEXT_MARGIN, to + TEXT_MARGIN);
            match parts.last_mut() {
                Some(last) if from <= last.1 => *last = (last.0.min(from), last.1.max(to)),
                _ => parts.push((from, to)),
            }
        }
        let height: i32 = parts.iter().map(|(top, bottom)| bottom - top).sum();
        (height <= self.area.height as i32 / 2).then_some(parts)
    }

    /// Adds lines read again, in reading order. One that says a part of what a line kept
    /// in its place says is that line seen in the margin, where it may be cut.
    fn add(&mut self, read: Vec<TextLine>) {
        for new in read {
            let (x, y) = new.bounds.center();
            if self
                .lines
                .iter()
                .any(|old| old.bounds.contains(x, y) && old.text.contains(&new.text))
            {
                continue;
            }
            let at = self
                .lines
                .iter()
                .position(|old| old.bounds.y > new.bounds.y)
                .unwrap_or(self.lines.len());
            self.lines.insert(at, new);
        }
    }
}

/// A key for every `TEXT_ROWS` rows of a frame, which changes when any pixel in them does.
fn row_keys(frame: &Frame) -> Vec<u64> {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mix = |h: u64, w: u64| (h ^ w).wrapping_mul(K).rotate_left(29);
    frame
        .rgba
        .chunks((frame.width as usize * 4 * TEXT_ROWS).max(1))
        .map(|rows| {
            let (words, rest) = rows.as_chunks::<8>();
            let h = words
                .iter()
                .fold(0, |h, word| mix(h, u64::from_le_bytes(*word)));
            rest.iter().fold(h, |h, b| mix(h, u64::from(*b)))
        })
        .collect()
}

/// Whether a window has next to nothing in its tree, as games and other apps that draw
/// their own interface do. Their text is read off the screen instead.
fn draws_itself(tree: &UiNode) -> bool {
    tree.walk()
        .into_iter()
        .skip(1)
        .filter(|(_, n)| !n.name.is_empty() || n.value.as_deref().is_some_and(|v| !v.is_empty()))
        .count()
        <= 1
}

impl Until {
    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(text) = &self.text {
            parts.push(format!("the text \"{text}\""));
        }
        if let Some(element) = &self.element {
            parts.push(format!("an element \"{element}\""));
        }
        match (parts.is_empty(), self.region.is_some()) {
            (true, _) => "a change in the region".into(),
            (false, true) => format!("{} in the region", parts.join(" or ")),
            (false, false) => parts.join(" or "),
        }
    }
}

/// What a wait for a text, an element, or a change has done so far.
struct Watch {
    /// When it has to be over. Nothing is started after this, and what is known to take
    /// longer than is left is not started either.
    deadline: Instant,
    /// When each window was last read, by its id and the pixels it had.
    reads: Vec<(u64, u64, Instant)>,
    /// Why text could not be read off the screen, if it could not.
    unread: Option<ControlError>,
    /// How long the last tree read took. Not every backend stops when its time is up, so
    /// no other one is started with less time than this.
    tree_took: Duration,
}

impl Watch {
    fn left(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

/// Until when text may be read off the screen, and whether this wait has read any yet. The
/// first read is only held to starting in time, since what is on screen already should be
/// found however short the wait. Later ones also have to be expected to end in time.
#[derive(Debug, Clone, Copy)]
struct ReadBy {
    deadline: Instant,
    read: bool,
}

/// The tree a wait last read, with what it was read for. When the wait fails, the picture
/// shown is of the same window, whose elements then need no second read.
struct WaitedTree {
    window: u64,
    pixels: u64,
    area: Rect,
    tree: UiNode,
}

/// How the elements are listed for the picture that comes with a wait that timed out.
#[derive(Debug, Clone, Copy, PartialEq)]
enum LateListing {
    /// Read for no longer than `LATE_LISTING`.
    Brief,
    /// Not read, since this window's tree takes long and not every backend can stop early.
    Skip,
}

/// The last frame a wait captured, with the window it is of, or None for the desktop.
type LastFrame = Option<(Capture, Option<WindowInfo>)>;

/// A frame of the screen and what it shows.
struct Seen {
    capture: Capture,
    /// The window, or None for the whole desktop.
    window: Option<WindowInfo>,
    hash: String,
}

impl Seen {
    fn new((capture, window): (Capture, Option<WindowInfo>)) -> Self {
        let hash = capture.frame.screen_hash();
        Self {
            capture,
            window,
            hash,
        }
    }

    fn target(&self) -> Option<u64> {
        self.window.as_ref().map(|w| w.id)
    }

    /// Whether nothing visible moved between two looks. The hash alone would miss a small
    /// spinner.
    fn same_as(&self, other: &Seen) -> bool {
        self.target() == other.target() && !self.capture.frame.moved_since(&other.capture.frame)
    }
}

/// What the screen last looked like, which can stand in for another look at it.
#[derive(Debug, Clone)]
struct Probe {
    /// The window the probe asked for.
    which: Which,
    /// The window it was of, or None for the whole desktop.
    target: Option<u64>,
    at: Instant,
    /// None when the window could not be captured.
    hash: Option<String>,
    /// The same screen, fine enough to tell whether something small on it moves.
    cells: Option<Cells>,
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

/// The frames `record_screen` took, shrunk to fit its picture.
struct Recorded {
    frames: Vec<Frame>,
    /// When each was taken, in milliseconds from the start.
    times: Vec<u64>,
    /// Of the last frame at full size.
    hash: String,
    /// The last capture, without its frame.
    capture: Capture,
    window: Option<WindowInfo>,
}

pub struct DesktopSession {
    guard: Guard,
    settings: DesktopSettings,
    screens: PathBuf,
    workdir: PathBuf,
    images: bool,
    view: Option<View>,
    /// The window as the model last saw it, shrunk like a screenshot, to tell whether a
    /// region of it has changed since.
    shown: Option<Frame>,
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
    /// Process ids of programs `open_app` started on a paired desktop's machine, ended
    /// there when the session shuts down.
    remote_apps: Vec<u32>,
    /// This machine's screen, where a DMA run's overlay draws, when the session's own
    /// screen is the paired game machine's. `record_screen` records the overlay here.
    overlay: Option<Guard>,
    last_hash: Option<String>,
    last_file: Option<PathBuf>,
    probe: Option<Probe>,
    /// The frame the current call's wait ended on, for the picture its reply shows. It is
    /// dropped when the call returns: a frame is tens of megabytes.
    settled: Option<Seen>,
    /// The text last read off a window.
    text: Option<ScreenText>,
    /// The frame the last call's wait ended on and when, if its picture was not shown and
    /// it is of a window whose text is read off the screen. A `ui_tree` sent right along
    /// with that call reads this instead of capturing the same window again.
    left: Option<(Seen, Instant)>,
    /// The tree the current call's wait last read.
    waited_tree: Option<WaitedTree>,
    /// Until when text may be read off the screen, during a wait.
    read_by: Option<ReadBy>,
    /// Seconds that reading a pixel of text takes here, going by the reads so far.
    read_pace: f64,
    /// Set when the current call's wait timed out, for the picture that comes with it.
    late: Option<LateListing>,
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

/// A rectangle argument in the pixels of the last screenshot, as `desktop_args` reads it.
fn rect_arg(args: &Value, key: &str) -> Result<Option<Rect>, ControlError> {
    let Some(given) = args.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let get = |k: &str| int_arg(given, k);
    match (get("x"), get("y"), get("width"), get("height")) {
        (Some(x), Some(y), Some(w), Some(h)) if w > 0 && h > 0 => Ok(Some(pixels(x, y, w, h))),
        _ => Err(ControlError::Failed(format!(
            "{key} has to be [left, top, right, bottom] in the pixels of the last screenshot"
        ))),
    }
}

fn pixels(x: i64, y: i64, w: i64, h: i64) -> Rect {
    Rect::new(
        x.clamp(0, i32::MAX as i64) as i32,
        y.clamp(0, i32::MAX as i64) as i32,
        w.clamp(1, i32::MAX as i64) as u32,
        h.clamp(1, i32::MAX as i64) as u32,
    )
}

/// Text as it is compared: lower case, with single spaces.
fn plain(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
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
            shown: None,
            elements: Vec::new(),
            listing: None,
            shot_pixels: 0,
            browsers: Vec::new(),
            apps: Vec::new(),
            remote_apps: Vec::new(),
            overlay: None,
            last_hash: None,
            last_file: None,
            probe: None,
            settled: None,
            text: None,
            left: None,
            waited_tree: None,
            read_by: None,
            read_pace: 0.0,
            late: None,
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

    /// Whether the screen is a paired desktop on another machine, where `open_app`
    /// starts programs.
    pub fn paired(&self) -> bool {
        self.backend() == "remote"
    }

    /// Gives a paired session this machine's screen too, where a DMA run's overlay draws,
    /// under the same scope. `record_screen` then records the overlay here, and the game
    /// machine only when asked for `"screen": "game"`. A session whose screen is this
    /// machine's already keeps it as it is.
    pub fn with_overlay_screen(mut self, desktop: Box<dyn Desktop>) -> Self {
        if self.paired() {
            let stop = self.guard.stop_signal().clone();
            self.overlay = Some(Guard::new(desktop, self.settings.scope.clone(), stop));
        }
        self
    }

    /// Whether the overlay is drawn on this machine while the screen is the paired game
    /// machine's, so the two are recorded apart.
    pub fn overlay_here(&self) -> bool {
        self.overlay.is_some()
    }

    /// Which machine the screen is, as recordings name it: `paired` or `local`.
    fn machine(&self) -> &'static str {
        if self.paired() { PAIRED } else { LOCAL }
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
                text.push_str(" After every action you are shown the window again, with that list, once it has settled. So do not take a screenshot after acting, or of a window you were just shown: decide from what the action showed you. A wait or a batch that fails shows it too. Give look: false on an action whose result you do not need to see, above all a key that only toggles something, such as pause, mute, or an overlay. To read one part closely after an action, give the action zoom: [left, top, right, bottom], in the last full screenshot's pixels, instead of zooming with a second call.");
                text.push_str(RECORD_PROMPT);
            } else {
                text.push_str(" This model does not take images, so read the list, and after acting call ui_tree or screenshot again to see what happened.");
            }
            text.push_str("\n\
                 - Click: click {\"element\": \"e7\"} is the most reliable. Otherwise click {\"x\": 412, \"y\": 88}, in the pixels of the last full screenshot (not the screen's own pixels). Right and double clicks: {\"button\": \"right\"}, {\"clicks\": 2}.\n\
                 - Type: type_text {\"element\": \"e4\", \"text\": \"hello\"} clicks the field and types into it; without element it types where the focus is. A newline in text presses Enter.\n\
                 - Keys: press_key {\"keys\": \"ctrl+s\"}. Several in order: {\"keys\": \"tab tab enter\"}. The same key again: {\"keys\": \"down\", \"repeat\": 5}.\n\
                 - Several actions you are sure of go in one desktop_batch: {\"actions\": [{\"tool\": \"click\", \"arguments\": {\"element\": \"e4\"}}, {\"tool\": \"type_text\", \"arguments\": {\"text\": \"hi\"}}, {\"tool\": \"press_key\", \"arguments\": {\"keys\": \"enter\"}}]}. Each step waits for the window to settle before the next, so a menu a click opens is there for the next click. That is one call for a whole form instead of one per field. Call a single action by itself, not as a batch of one.\n\
                 - Small text: screenshot with x, y, width, and height zooms into part of the last screenshot so you can read it. Clicks still use the full screenshot's pixels.\n\
                 - An element the list left out: ui_tree {\"find\": \"Save\"} searches the whole window. Games and apps that draw their own interface have no elements; click them by x and y, or ui_tree reads their text off the screen.\n\
                 - Loading or animating: wait_for_screen returns once the window is still. When you know what should come, wait for that in one call instead of looking again and again: {\"text\": \"Ready\"}, {\"element\": \"Continue\"}, or {\"region\": [left, top, right, bottom]} for a part of the last screenshot to change. It is a desktop_batch step too: click Play, wait for \"Join\", click Join.\n\
                 - Windows with like titles: list_windows gives each a window_id, which every tool that takes a window accepts and which stays the same when the title changes.\n\
                 - A program you built in the working directory, such as a game: open_app {\"path\": \"target/release/game.exe\"} starts it and approves its window. open_browser does the same for a web page.\n\
                 These tools are the only way to the screen. Never write or run a script or a shell command that moves the mouse, presses keys, finds, focuses, or resizes windows, or captures the screen (pyautogui, pynput, pywinauto, SendKeys, user32 calls such as SetCursorPos or SendInput, AutoHotkey, and the like): the runtime refuses it before it runs, and it costs a step.");
        } else {
            text.push_str(" Mouse and keyboard control is off for this run, so you can look but not click or type. screenshot shows a window and lists its elements; screenshot with x, y, width, and height zooms in to read small text; ui_tree {\"find\": \"...\"} searches a window's elements and text; wait_for_screen waits for it to stop changing, or for a text, an element, or a change in a region, so wait once instead of taking screenshots again and again; list_windows gives each window an exact window_id for when titles are alike. open_app starts a program you built in the working directory and open_browser a web page, each with its window approved for this run.");
            if self.images {
                text.push_str(RECORD_PROMPT);
            }
            text.push_str("\n\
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
        if self.paired() {
            let installed = self.guard.installed_target();
            text.push_str(&paired_prompt(
                self.allow_control(),
                self.images,
                installed.as_ref(),
            ));
            if self.overlay.is_some() && self.images {
                text.push_str(OVERLAY_HERE_PROMPT);
            }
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
        let window = json!({"type": "string", "description": "Part of one approved window's title, matching only it. Default: the front most approved window."});
        let window_id = json!({"type": "integer", "description": "Exact id from list_windows, instead of a title."});
        let look = json!({"type": "boolean", "description": "Show the settled window afterwards. Default true. Give false for a key that only toggles something. A failed wait or batch shows it anyway."});
        let zoom = json!({"type": "array", "items": {"type": "integer"}, "description": "Show only this part afterwards, at full resolution: [left, top, right, bottom] in last full screenshot pixels."});
        let mut specs = vec![
            spec(
                SCREENSHOT_TOOL,
                "Capture an approved window. The image may be shrunk; click, scroll, and drag coordinates are pixels in it. x, y, width, and height instead zoom into part of the last screenshot at full resolution, for reading only: coordinates keep referring to the full screenshot.",
                json!({
                    "window": window, "window_id": window_id,
                    "x": {"type": "integer", "description": "Zoom left edge, in last screenshot pixels."},
                    "y": {"type": "integer", "description": "Zoom top edge, in last screenshot pixels."},
                    "width": {"type": "integer", "description": "Zoom width."},
                    "height": {"type": "integer", "description": "Zoom height."}
                }),
                &[],
            ),
            spec(
                RECORD_TOOL,
                "Show four frames of an approved window, 250 ms apart, for changes a still image misses. One picture, ordered left to right, then top to bottom. Click coordinates keep referring to the last full screenshot, not this picture.",
                if self.overlay.is_some() {
                    json!({
                        "window": window, "window_id": window_id,
                        "screen": {"type": "string", "enum": ["overlay", "game"], "description": "Machine to record. overlay (default): this one, where the overlay is drawn, the only evidence of live visual tracking. game: the paired game machine, without the overlay."}
                    })
                } else {
                    json!({"window": window, "window_id": window_id})
                },
                &[],
            ),
            spec(
                UI_TREE_TOOL,
                "List an approved window's accessibility elements with their text and state. Each gets an id such as e7 for click, type_text, scroll, and hover. Games and apps that draw their own interface have no tree; their on-screen text is read instead, as elements you can click the same way.",
                json!({
                    "window": window, "window_id": window_id,
                    "read_text": {"type": "boolean", "description": "Also read on-screen text when there is a tree. Automatic when the tree is nearly empty."},
                    "find": {"type": "string", "description": "Only elements whose name, id, role, or text contains this, ignoring case."},
                    "region": {"type": "array", "items": {"type": "integer"}, "description": "Only this part: [left, top, right, bottom] in last full screenshot pixels. Smaller reads faster."},
                    "max_depth": {"type": "integer", "description": "Depth, 1 to 25. Default 12."}
                }),
                &[],
            ),
            spec(
                LIST_WINDOWS_TOOL,
                "List open approved windows with window_id, size, and focus. An id stays the same while the window is open, even if its title changes.",
                json!({}),
                &[],
            ),
            spec(
                WAIT_TOOL,
                "Wait until an approved window stops changing, or for text, element, or region, however much else moves. Returns as soon as that happens; fails after timeout_ms. Either way shows the window. Use it instead of repeated screenshots.",
                json!({
                    "text": {"type": "string", "description": "Wait for this text, ignoring case. Text a game draws counts."},
                    "element": {"type": "string", "description": "Wait for an element with this name or role, such as \"Continue\". The next action can use it as its element."},
                    "region": {"type": "array", "items": {"type": "integer"}, "description": "[left, top, right, bottom] in last full screenshot pixels. Alone: wait until this part differs from when you last saw it. With text or element: look only here, which is faster."},
                    "timeout_ms": {"type": "integer", "minimum": WAIT_LIMITS_MS.0, "maximum": WAIT_LIMITS_MS.1, "description": format!(
                        "Default {}, or {} with text, element, or region.",
                        WAIT_FOR_SCREEN.as_millis(),
                        WAIT_FOR_CONDITION.as_millis()
                    )},
                    "window": window, "window_id": window_id, "look": look, "zoom": zoom
                }),
                &[],
            ),
            spec(
                BROWSER_TOOL,
                "Open a web page in a new browser window with a clean profile. The window is approved for this run and closed when it ends. For programs use open_app.",
                json!({"url": {"type": "string", "description": "An http(s) URL, or an .html file in the working directory."}}),
                &["url"],
            ),
            spec(
                APP_TOOL,
                &match (self.paired(), self.guard.installed_target()) {
                    (true, Some(t)) => format!(
                        "Start a program on the paired machine this run's screen shows, and approve its window for this run. The game installed there starts in place with {}; any other program must be in the working directory, and is copied there first. A program not running there yet is a reason to use this, not to stop. Closed when the run ends.",
                        crate::delegate::installed_programs(&t)
                    ),
                    (true, None) => "Copy a program from the working directory to the paired machine this run's screen shows, start it, and approve its window for this run. A program not running there yet is a reason to use this, not to stop. Closed when the run ends.".to_string(),
                    (false, _) => "Start a program from the working directory, such as a game you built, and approve its window for this run. Windows of programs started from the shell are not approved. Closed when the run ends.".to_string(),
                },
                json!({
                    "path": {"type": "string", "description": if self.guard.installed_target().is_some() {
                        "The installed game's full path on the paired machine, or a path in the working directory, such as target/release/game.exe."
                    } else {
                        "Path in the working directory, such as target/release/game.exe."
                    }},
                    "args": {"type": "array", "items": {"type": "string"}, "description": "Program arguments."}
                }),
                &["path"],
            ),
        ];
        if self.allow_control() {
            let element = json!({"type": "string", "description": "Instead of x and y: an id from the last screenshot or ui_tree, such as e7, or an exact role or name, such as \"Done\"."});
            let x = json!({"type": "integer", "description": "Pixels from the last full screenshot's left."});
            let y = json!({"type": "integer", "description": "Pixels from the last full screenshot's top."});
            specs.extend([
                spec(
                    CLICK_TOOL,
                    "Click an element, or a point, in an approved window.",
                    json!({
                        "x": x, "y": y, "element": element,
                        "button": {"type": "string", "enum": ["left", "right", "middle"]},
                        "clicks": {"type": "integer", "description": "2 double, 3 triple. Default 1."},
                        "window_id": window_id, "look": look, "zoom": zoom
                    }),
                    &[],
                ),
                spec(
                    TYPE_TOOL,
                    "Type text into an approved window, clicking element first if given. Newlines press Enter.",
                    json!({"text": {"type": "string"}, "element": element, "window": window, "window_id": window_id, "look": look, "zoom": zoom}),
                    &["text"],
                ),
                spec(
                    KEY_TOOL,
                    "Press keys in an approved window. Combinations that switch windows (alt+tab, the Windows key) are refused.",
                    json!({
                        "keys": {"type": "string", "description": "A key such as esc, a combination such as ctrl+s, or several in order, such as \"tab tab enter\"."},
                        "repeat": {"type": "integer", "description": "Times to press them. Default 1."},
                        "window": window, "window_id": window_id, "look": look, "zoom": zoom
                    }),
                    &["keys"],
                ),
                spec(
                    SCROLL_TOOL,
                    "Scroll the wheel at a point or element. dy is notches down (negative is up), dx notches right.",
                    json!({"x": x, "y": y, "element": element, "dy": {"type": "integer"}, "dx": {"type": "integer"}, "window_id": window_id, "look": look, "zoom": zoom}),
                    &[],
                ),
                spec(
                    DRAG_TOOL,
                    "Drag with the left button between two points, in last full screenshot pixels.",
                    json!({"from_x": {"type": "integer"}, "from_y": {"type": "integer"}, "to_x": {"type": "integer"}, "to_y": {"type": "integer"}, "window_id": window_id, "look": look, "zoom": zoom}),
                    &["from_x", "from_y", "to_x", "to_y"],
                ),
                spec(
                    HOVER_TOOL,
                    "Move the pointer over a point or element without pressing, to show a tooltip or hover menu.",
                    json!({"x": x, "y": y, "element": element, "window_id": window_id, "look": look, "zoom": zoom}),
                    &[],
                ),
                spec(
                    BATCH_TOOL,
                    "Run 2 to 20 desktop actions in order, such as filling a form. Call a single action by itself instead. The window settles between steps, so a menu or dialog one opens is there for the next; for something slower add a wait_for_screen step with text or element. Each step is checked against the approved windows, and the batch stops at the first failure. The window is shown once, at the end or where it stopped.",
                    json!({
                        "actions": {
                            "type": "array",
                            "description": "Steps, in order.",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "tool": {"type": "string", "enum": ["click", "type_text", "press_key", "scroll", "drag", "hover", "focus_window", "wait_for_screen"]},
                                    "arguments": {"type": "object", "description": "That tool's arguments. Without a window, the batch's is used."}
                                },
                                "required": ["tool", "arguments"],
                                "additionalProperties": false
                            }
                        },
                        "window": window, "window_id": window_id, "look": look, "zoom": zoom
                    }),
                    &["actions"],
                ),
                spec(
                    FOCUS_TOOL,
                    "Bring an approved window to the front with keyboard focus, such as before press_key.",
                    json!({"window": window, "window_id": window_id, "look": look, "zoom": zoom}),
                    &[],
                ),
                spec(
                    CLOSE_TOOL,
                    "Ask an approved window to close, as its close button would. The app may ask about unsaved work.",
                    json!({"window": window, "window_id": window_id}),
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
        // A zoom that cannot be shown is said so before anything is done.
        let looks = LOOK_AFTER.contains(&name) && !self.batching;
        let zoom = if looks && (self.allow_control() || name == WAIT_TOOL) {
            match self.zoom_asked(args) {
                Ok(zoom) => zoom,
                Err(e) => return DesktopReply::error(e),
            }
        } else {
            None
        };
        if name != UI_TREE_TOOL {
            self.left = None;
        }
        let started = Instant::now();
        let before = self.spent;
        let result = match name {
            SCREENSHOT_TOOL => self.screenshot_tool(args),
            RECORD_TOOL => self.record_tool(args),
            UI_TREE_TOOL => self.ui_tree(args),
            LIST_WINDOWS_TOOL => self.list_windows(),
            WAIT_TOOL => self.wait_tool(args),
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
            FOCUS_TOOL => self.focus(args),
            CLOSE_TOOL => self.close(args),
            other => Err(ControlError::NotFound(format!("no desktop tool named `{other}`"))),
        };
        let mut reply = result.unwrap_or_else(DesktopReply::error);
        // A wait or a batch that failed shows what it last captured even when the call asked
        // not to look, since what to do next depends on it.
        if looks && !reply.stopped() && (!reply.ok || wants_look(args)) {
            self.look_after(&mut reply, zoom);
        }
        if !self.batching {
            self.waited_tree = None;
            self.late = None;
            let read = self.text.as_ref().map(|t| t.window);
            self.left = self
                .settled
                .take()
                .filter(|seen| read.is_some() && seen.target() == read)
                .zip(self.probe.as_ref().map(|p| p.at));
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
    /// the reply stays as it was. With `zoom` only that part of it is shown, unless the
    /// action left it nothing to show, as when the window shrank.
    ///
    /// A failed reply keeps its error and its fields, and the window comes after them.
    fn look_after(&mut self, reply: &mut DesktopReply, zoom: Option<(Rect, View)>) {
        if !self.images {
            return;
        }
        let Some(seen) = self.settled.take() else {
            return;
        };
        let fits = zoom.filter(|(wanted, view)| {
            view.window == seen.target()
                && self.zoom_part(*wanted, *view, seen.capture.area).is_ok()
        });
        let note = if zoom.is_some() && fits.is_none() {
            " The part to zoom into is not there any more, so this is all of it."
        } else {
            ""
        };
        let Ok(shot) = self.show(seen, fits) else {
            return;
        };
        if reply.ok {
            if let Some(at) = reply.content.rfind("Take a screenshot to") {
                reply.content.truncate(at);
            }
            let done = reply.content.trim_end().to_string();
            reply.content = format!("{done}\nThe window now:{note} {}", shot.content);
        } else {
            reply
                .content
                .push_str(&format!("{LAST_CAPTURED}{note} {}", shot.content));
        }
        reply.image = shot.image;
        if let (Some(into), Some(from)) = (reply.extra.as_object_mut(), shot.extra.as_object()) {
            for (key, value) in from {
                into.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
    }

    /// The part of the last screenshot a call asks to be shown afterwards, checked against
    /// that screenshot.
    fn zoom_asked(&mut self, args: &Value) -> Result<Option<(Rect, View)>, ControlError> {
        if !self.images || !wants_look(args) {
            return Ok(None);
        }
        let Some(wanted) = rect_arg(args, "zoom")? else {
            return Ok(None);
        };
        let view = self.view.ok_or_else(|| {
            ControlError::Failed("take a screenshot before asking to zoom into part of it".into())
        })?;
        let (x, y) = self.origin_of(view);
        let area = Rect::new(x, y, view.area.width, view.area.height);
        self.zoom_part(wanted, view, area)?;
        Ok(Some((wanted, view)))
    }

    /// `screenshot`, with an optional region of the last screenshot to zoom into.
    fn screenshot_tool(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let which = Which::of(args)?;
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
                Some(pixels(x, y, w, h))
            }
            (None, None, None, None) => None,
            _ => {
                return Err(ControlError::Failed(
                    "to zoom, give x, y, width, and height in the pixels of the last screenshot"
                        .into(),
                ));
            }
        };
        self.screenshot_of(&which, region)
    }

    /// `record_screen`: four timed frames of one window in one picture. The last
    /// screenshot stays the one that clicks, zooms, and waits for a region refer to.
    fn record_tool(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let which = Which::of(args)?;
        // In a DMA run the overlay is drawn on this machine and the game on the paired
        // one, so the overlay is recorded here unless the game is asked for.
        let game = match str_arg(args, "screen") {
            None | Some("overlay") => false,
            Some("game") => true,
            Some(other) => {
                return Err(ControlError::Failed(format!(
                    "screen has to be \"overlay\" or \"game\", not \"{other}\""
                )));
            }
        };
        let on_overlay = self.overlay.is_some() && !game;
        let recorded = if on_overlay {
            self.record_overlay(&which)?
        } else {
            // A paired desktop keeps to the times on its own machine, in one exchange.
            // One that cannot is captured frame by frame, like this machine's own desktop.
            match self.paired().then(|| self.record_there(&which)) {
                Some(Err(ControlError::Unsupported(_))) | None => self.record_here(which)?,
                Some(recorded) => recorded?,
            }
        };
        let machine = if on_overlay { LOCAL } else { self.machine() };
        let Recorded {
            frames,
            times,
            hash,
            capture,
            window,
        } = recorded;
        let sheet = contact_sheet(&frames);
        let bytes = sheet
            .to_jpeg(SCREENSHOT_QUALITY)
            .map_err(|e| ControlError::Failed(e.to_string()))?;
        let path = self.next_shot_path("record");
        save_shot(&path, &bytes)?;
        self.last_hash = Some(hash.clone());
        self.last_file = Some(path.clone());
        let what = match &window {
            Some(w) => format!("window \"{}\" (window_id {})", w.title, w.id),
            None => "the desktop".into(),
        };
        let at: Vec<String> = times.iter().map(u64::to_string).collect();
        let mut content = format!(
            "Four timed frames of {what}, taken at {} ms, in order from left to right and then top to bottom: {}x{} pixels in all. Click coordinates do not refer to this picture but to the last full screenshot. Saved as {}.",
            at.join(", "),
            sheet.width,
            sheet.height,
            path.display()
        );
        if self.overlay.is_some() {
            content.push_str(if on_overlay {
                " It is of this machine, where the overlay is drawn."
            } else {
                " It is of the paired game machine, which does not show the overlay drawn on this machine, so it is no evidence of live visual tracking; record the overlay without screen: \"game\" for that."
            });
        }
        if !self.images {
            content.push_str(
                " This model does not take images, so the picture is not shown. Use ui_tree to read the window.",
            );
        }
        let screenshot = path.display().to_string();
        let mut extra = json!({
            "screenshot": screenshot,
            "screen_hash": hash,
            "method": capture.method,
            "area": capture.area,
            "frames_at_ms": times,
            "machine": machine,
        });
        if self.overlay.is_some() {
            extra["overlay_machine"] = json!(LOCAL);
        }
        // A recording of the game machine shows no overlay drawn here.
        drop_off_machine_timing(&mut extra);
        Ok(DesktopReply {
            ok: true,
            content,
            image: self.images.then(|| ScreenImage {
                path,
                hash: hash.clone(),
                bytes,
            }),
            extra,
        })
    }

    /// Takes the frames of `record_screen` one by one on this machine's screen, where a
    /// DMA run's overlay is drawn, of the window picked before the first. With no window
    /// named that is the front most approved one, a click-through overlay included.
    fn record_overlay(&mut self, which: &Which) -> Result<Recorded, ControlError> {
        let (cell_w, cell_h) = self.record_cell();
        let overlay = self
            .overlay
            .as_mut()
            .ok_or_else(|| ControlError::Failed("this machine's screen is not open".into()))?;
        let picked = match which {
            Which::Front if overlay.scope().full_desktop() => None,
            Which::Front => Some(
                overlay
                    .approved_windows()?
                    .into_iter()
                    .find(|w| !w.minimized)
                    .ok_or_else(|| {
                        ControlError::NotFound(format!(
                            "no approved window is open on this machine, where the overlay is drawn. Approved: {}",
                            overlay.scope().describe()
                        ))
                    })?,
            ),
            Which::Title(t) => Some(overlay.pick_window(Some(t))?),
            Which::Id(id) => Some(overlay.window_by_id(*id)?),
        };
        let target = picked
            .as_ref()
            .map_or(CaptureTarget::Desktop, |w| CaptureTarget::Window(w.id));
        let started = Instant::now();
        let mut frames = Vec::new();
        let mut times = Vec::new();
        let mut last = None;
        for number in 0..RECORD_FRAMES {
            std::thread::sleep((RECORD_EVERY * number).saturating_sub(started.elapsed()));
            times.push(started.elapsed().as_millis() as u64);
            let mut capture = overlay.capture_fresh(&target)?;
            let frame = std::mem::take(&mut capture.frame);
            if number + 1 == RECORD_FRAMES {
                last = Some((frame.screen_hash(), capture));
            }
            frames.push(frame.fit_into(cell_w, cell_h).0);
        }
        self.spent.captures += RECORD_FRAMES;
        self.spent.capturing += started.elapsed();
        let (hash, capture) =
            last.ok_or_else(|| ControlError::Failed("no frame was captured".into()))?;
        Ok(Recorded {
            frames,
            times,
            hash,
            capture,
            window: picked,
        })
    }

    /// The largest a frame may be in the picture `record_screen` makes.
    fn record_cell(&self) -> (u32, u32) {
        let (max_w, max_h) = self.settings.max_image;
        ((max_w / 2).max(1), (max_h / 2).max(1))
    }

    /// Takes the frames of `record_screen` one by one, timed on this machine.
    fn record_here(&mut self, mut which: Which) -> Result<Recorded, ControlError> {
        let (cell_w, cell_h) = self.record_cell();
        let started = Instant::now();
        let mut frames = Vec::new();
        let mut times = Vec::new();
        let mut last = None;
        for number in 0..RECORD_FRAMES {
            std::thread::sleep((RECORD_EVERY * number).saturating_sub(started.elapsed()));
            times.push(started.elapsed().as_millis() as u64);
            let (mut capture, window) = self.capture_of(&which, true)?;
            // The rest are of the same window, even when another comes to the front.
            if let Some(w) = &window {
                which = Which::Id(w.id);
            }
            let frame = std::mem::take(&mut capture.frame);
            if number + 1 == RECORD_FRAMES {
                last = Some((frame.screen_hash(), capture, window));
            }
            frames.push(frame.fit_into(cell_w, cell_h).0);
        }
        let (hash, capture, window) =
            last.ok_or_else(|| ControlError::Failed("no frame was captured".into()))?;
        Ok(Recorded {
            frames,
            times,
            hash,
            capture,
            window,
        })
    }

    /// Has the desktop's own machine take the frames of `record_screen`, all of the window
    /// picked before the first one. The times are the ones measured there.
    fn record_there(&mut self, which: &Which) -> Result<Recorded, ControlError> {
        let (cell_w, cell_h) = self.record_cell();
        let picked = if *which == Which::Front && self.guard.scope().full_desktop() {
            None
        } else {
            Some(self.pick(which)?)
        };
        let target = picked
            .as_ref()
            .map_or(CaptureTarget::Desktop, |w| CaptureTarget::Window(w.id));
        let due: Vec<Duration> = (0..RECORD_FRAMES).map(|n| RECORD_EVERY * n).collect();
        let started = Instant::now();
        let taken = self.guard.record(&target, &due)?;
        self.spent.captures += RECORD_FRAMES;
        self.spent.capturing += started.elapsed();
        let mut frames = Vec::new();
        let mut times = Vec::new();
        let mut last = None;
        let count = taken.len();
        for (i, mut shot) in taken.into_iter().enumerate() {
            times.push(shot.at.as_millis() as u64);
            let frame = std::mem::take(&mut shot.capture.frame);
            if i + 1 == count {
                last = Some((frame.screen_hash(), shot));
            }
            frames.push(frame.fit_into(cell_w, cell_h).0);
        }
        let (hash, shot) =
            last.ok_or_else(|| ControlError::Failed("no frame was captured".into()))?;
        // Its title as of the last frame, as when the frames are taken one by one.
        let window = picked.map(|w| shot.windows.into_iter().find(|n| n.id == w.id).unwrap_or(w));
        Ok(Recorded {
            frames,
            times,
            hash,
            capture: shot.capture,
            window,
        })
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

    /// The approved window a tool means.
    fn pick(&mut self, which: &Which) -> Result<WindowInfo, ControlError> {
        match which {
            Which::Front => self.guard.pick_window(None),
            Which::Title(title) => self.guard.pick_window(Some(title)),
            Which::Id(id) => self.guard.window_by_id(*id),
        }
    }

    /// The window a call looks at once it is done: the one it names, or for a zoom the
    /// one the zoom was measured in.
    fn looks_at(&self, args: &Value) -> Result<Which, ControlError> {
        let which = Which::of(args)?;
        let zooms =
            self.images && wants_look(args) && args.get("zoom").is_some_and(Value::is_object);
        Ok(match self.view.and_then(|v| v.window) {
            Some(id) if zooms && which == Which::Front => Which::Id(id),
            _ => which,
        })
    }

    /// The window a pointer action must land on: the one `window_id` names, if any. Its
    /// point has to have been read from that window, or a dialog of it.
    fn aim(&mut self, args: &Value) -> Result<Option<u64>, ControlError> {
        let Which::Id(id) = Which::of(args)? else {
            return Ok(None);
        };
        self.guard.window_by_id(id)?;
        let from = if let Some(element) = str_arg(args, "element") {
            Some((self.element(element)?.window, "that element is"))
        } else if args.get("x").is_some() || args.get("from_x").is_some() {
            let window = self.view.and_then(|v| v.window);
            window.map(|w| (w, "the last screenshot, which the point refers to, was"))
        } else {
            None
        };
        if let Some((window, what)) = from
            && !self.guard.belongs_to(window, id)?
        {
            return Err(ControlError::Failed(format!(
                "{what} of window {window}, not window {id}. Take a screenshot with window_id {id} first"
            )));
        }
        Ok(Some(id))
    }

    /// Captures what a tool or a check should see: a window by title, the front most
    /// approved window, or the whole desktop when it is approved and no window is named.
    pub fn capture(
        &mut self,
        title: Option<&str>,
    ) -> Result<(Capture, Option<WindowInfo>), ControlError> {
        self.capture_of(&Which::titled(title), false)
    }

    /// `capture`, which with `fresh` never answers with a frame kept from a moment ago.
    fn capture_of(
        &mut self,
        which: &Which,
        fresh: bool,
    ) -> Result<(Capture, Option<WindowInfo>), ControlError> {
        if *which == Which::Front && self.guard.scope().full_desktop() {
            let capture = self.take_frame(&CaptureTarget::Desktop, fresh)?;
            return Ok((capture, None));
        }
        let window = self.pick(which)?;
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

    fn see(&mut self, which: &Which, fresh: bool) -> Result<Seen, ControlError> {
        Ok(Seen::new(self.capture_of(which, fresh)?))
    }

    /// Captures what a zoom should cut its part from: the window the last screenshot
    /// showed, since that is what the region was measured in, even when another approved
    /// window has come to the front since.
    fn capture_again(
        &mut self,
        view: View,
        which: &Which,
    ) -> Result<(Capture, Option<WindowInfo>), ControlError> {
        let Some(window) = self.viewed_window(view, which)? else {
            return self.capture_of(which, false);
        };
        let capture = self.take_frame(&CaptureTarget::Window(window.id), false)?;
        Ok((capture, Some(window)))
    }

    /// The window a screenshot showed, or None when it was of the whole desktop. A region
    /// measured in it says nothing about another window, so `which` may not name one.
    fn viewed_window(
        &mut self,
        view: View,
        which: &Which,
    ) -> Result<Option<WindowInfo>, ControlError> {
        let Some(id) = view.window else {
            return Ok(None);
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
        let other = match which {
            Which::Front => None,
            Which::Title(t) if window.title.to_lowercase().contains(&t.to_lowercase()) => None,
            Which::Title(t) => Some(format!("\"{t}\"")),
            Which::Id(named) => (*named != id).then(|| format!("window {named}")),
        };
        match other {
            None => Ok(Some(window)),
            Some(other) => Err(ControlError::Failed(format!(
                "the last screenshot was of \"{}\", not {other}. Take a screenshot of {other} first, then give the region in it",
                window.title
            ))),
        }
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
        let (capture, window) = self
            .capture_of(&Which::titled(title), true)
            .map_err(|e| e.to_string())?;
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
                target.is_some() && self.pick(&Which::Front).ok().map(|w| w.id) == target
            };
            if same {
                if let Some(kept) = self.probe.as_mut() {
                    kept.answers_stuck = false;
                }
                self.last_hash = Some(hash.clone());
                return Some(hash);
            }
        }
        let seen = self.see(&Which::Front, false).ok()?;
        self.note_probe(&Which::Front, &seen);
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
        self.probe_which(&Which::titled(title))
    }

    /// `probe_window` for the window a tool call acts on, however the call names it.
    pub fn probe_call(&mut self, name: &str, args: &Value) -> Option<String> {
        let read = match desktop_args::read_call(name, args) {
            Some(Ok((_, read))) => Some(read),
            _ => None,
        };
        let which = self.looks_at(read.as_ref().unwrap_or(args)).ok()?;
        self.probe_which(&which)
    }

    fn probe_which(&mut self, which: &Which) -> Option<String> {
        if let Some(kept) = self.probe.as_mut()
            && !kept.stale
            && kept.which == *which
        {
            if kept.answers_after && kept.just_returned() {
                kept.answers_after = false;
                return kept.hash.clone();
            }
            if kept.hash.is_some() && kept.at.elapsed() < PROBE_REUSE {
                return kept.hash.clone();
            }
        }
        let seen = self.see(which, false).ok()?;
        self.note_probe(which, &seen);
        Some(seen.hash)
    }

    /// Keeps a look that was not part of waiting after an action. When nothing has been
    /// done since the look before it, the two also tell whether the window moves on its
    /// own.
    fn note_probe(&mut self, which: &Which, seen: &Seen) {
        let target = seen.target();
        let cells = seen.capture.frame.cells();
        if let Some(before) = self.probe.as_ref().filter(|p| !p.stale)
            && before.target == target
            && let Some(hash) = &before.hash
        {
            // Something large has to change for a window to count as moving, since a caret
            // or a clock does not keep it from settling. A small spinner a wait ran into
            // has to stop before the window counts as still again.
            if *hash != seen.hash {
                self.moving = Some(target);
            } else if before.at.elapsed() >= PROBE_REUSE
                && self.moving == Some(target)
                && before.cells.as_ref().is_some_and(|b| !b.differ(&cells))
            {
                self.moving = None;
            }
        }
        self.probe = Some(Probe {
            which: which.clone(),
            target,
            at: Instant::now(),
            hash: Some(seen.hash.clone()),
            cells: Some(cells),
            stale: false,
            returned: None,
            answers_after: false,
            answers_stuck: false,
        });
    }

    /// Keeps what a wait ended on, for the reply's picture and the probes after the call.
    /// `last` is None when the window could not be captured.
    fn note_settled(&mut self, which: &Which, last: Option<Seen>, still: bool) {
        if let Some(seen) = &last {
            let target = seen.target();
            if !still {
                self.moving = Some(target);
            } else if self.moving == Some(target) {
                self.moving = None;
            }
        }
        self.probe = Some(Probe {
            which: which.clone(),
            target: last.as_ref().and_then(Seen::target),
            at: Instant::now(),
            hash: last.as_ref().map(|s| s.hash.clone()),
            cells: last.as_ref().map(|s| s.capture.frame.cells()),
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
        self.waited_tree = None;
        self.late = None;
    }

    /// Sends an action through the guard. What was seen before it is out of date even if
    /// it fails, since part of it may have been done.
    fn act(&mut self, action: &Action, window: Option<u64>) -> Result<(), ControlError> {
        self.invalidate_probe();
        self.guard.perform(action, window)
    }

    /// Whether the current call has already waited for this window, with nothing done to
    /// it since.
    fn is_settled(&self, which: &Which) -> bool {
        self.settled.is_some()
            && self
                .probe
                .as_ref()
                .is_some_and(|p| !p.stale && p.which == *which)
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
    fn settle(&mut self, which: &Which) -> Option<String> {
        let start = Instant::now();
        let mut last: Option<Seen> = None;
        let mut looks = 0;
        let mut failed = false;
        let still = loop {
            std::thread::sleep(SETTLE_POLL);
            let looked = Instant::now();
            match self.see(which, true) {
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
            // Another look has to fit in as well, not only the wait before it.
            if looks >= 2 && start.elapsed() + SETTLE_POLL + looked.elapsed() > limit {
                break false;
            }
        };
        let hash = last.as_ref().map(|l| l.hash.clone());
        self.note_settled(which, last, still);
        self.spent.settling += start.elapsed();
        hash
    }

    /// Captures a window and shows it to the model. `region` is in the pixels of the last
    /// screenshot, so a model can zoom into a part it wants to read more closely; the
    /// full resolution pixels of that part are shown, and click coordinates keep
    /// referring to the full screenshot.
    fn screenshot_of(
        &mut self,
        which: &Which,
        region: Option<Rect>,
    ) -> Result<DesktopReply, ControlError> {
        let zoom = region.zip(self.view);
        let seen = match zoom {
            Some((_, view)) => Seen::new(self.capture_again(view, which)?),
            None => {
                let seen = self.see(which, false)?;
                self.note_probe(which, &seen);
                if let Some(probe) = self.probe.as_mut() {
                    probe.answers_stuck = true;
                }
                seen
            }
        };
        self.show(seen, zoom)
    }

    /// The desktop rectangle a region of the last screenshot covers now, inside the
    /// captured `area`. It has to be there and large enough to be worth reading.
    fn zoom_part(&mut self, wanted: Rect, view: View, area: Rect) -> Result<Rect, ControlError> {
        let part = self
            .desktop_part(wanted, view)?
            .intersect(&area)
            .ok_or_else(|| outside(wanted, view))?;
        if part.width < MIN_ZOOM || part.height < MIN_ZOOM {
            return Err(ControlError::Failed(format!(
                "the region {wanted} is too small to zoom into. Give a region of at least {MIN_ZOOM}x{MIN_ZOOM} pixels"
            )));
        }
        Ok(part)
    }

    /// The desktop rectangle a region of the last screenshot covers now.
    fn desktop_part(&mut self, wanted: Rect, view: View) -> Result<Rect, ControlError> {
        let inside = wanted
            .intersect(&Rect::new(0, 0, view.width, view.height))
            .ok_or_else(|| outside(wanted, view))?;
        let (x, y) = self.origin_of(view);
        let full = |v: u32| (v as f64 / view.scale).round();
        Ok(Rect::new(
            x + full(inside.x as u32) as i32,
            y + full(inside.y as u32) as i32,
            (full(inside.width) as u32).max(1),
            (full(inside.height) as u32).max(1),
        ))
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
                let part = self.zoom_part(wanted, view, area)?;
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
        let mut said = String::new();
        if let Some((_, view)) = zoom
            && !self.images
            && let Ok(lines) = self.text_in_part(&capture, shown)
        {
            for line in lines {
                let (x, y) = line.bounds.center();
                if let Some((x, y)) = self.view_point(view, x, y) {
                    let text = flatten(&line.text, 120);
                    said.push_str(&format!("\n\"{text}\" at ({x}, {y})"));
                }
            }
        }
        let whole = zoom.map(|_| std::mem::take(&mut capture.frame));
        let encoding = std::thread::spawn(move || {
            let (small, _) = frame.fit_into(max_w, max_h);
            let encoded = small.to_jpeg(SCREENSHOT_QUALITY);
            // What a later wait for a region compares with is the whole window.
            let kept = whole.map_or(small, |whole| whole.fit_into(max_w, max_h).0);
            (encoded, kept)
        });
        let path = self.next_shot_path("screen");
        let what = match &window {
            Some(w) => format!("window \"{}\" (window_id {})", w.title, w.id),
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
        if !said.is_empty() {
            content.push_str(" This model does not take images, so the picture is not shown. The text in that part, with where it is in the full screenshot:");
            content.push_str(&said);
        } else if !self.images {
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
        let (encoded, kept) = encoding
            .join()
            .map_err(|_| ControlError::Failed("encoding the screenshot failed".into()))?;
        let png = encoded.map_err(|e| ControlError::Failed(e.to_string()))?;
        self.shown = Some(kept);
        save_shot(&path, &png)?;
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
        let waited = self.waited_tree.take().filter(|t| {
            t.window == window
                && t.pixels == key.pixels
                && t.area == view.area
                && (t.area.x, t.area.y) == key.origin
                && (self.late.is_some() || !t.tree.truncated)
        });
        // What was read in a hurry may lack elements, so it is not kept for later.
        let (tree, keep, cut) = match (waited, self.late) {
            (Some(waited), _) => {
                let cut = waited.tree.truncated;
                (waited.tree, false, cut)
            }
            (None, None) => (self.guard.ui_tree(window, LISTING_LIMITS)?, true, false),
            (None, Some(LateListing::Brief)) => {
                let tree = self
                    .guard
                    .ui_tree_within(window, LISTING_LIMITS, LATE_LISTING)?;
                let cut = tree.truncated;
                (tree, false, cut)
            }
            (None, Some(LateListing::Skip)) => {
                self.elements.clear();
                return Ok(Some(
                    "Its elements are not listed, since this window is slow to give them. ui_tree reads them."
                        .into(),
                ));
            }
        };
        let mut text = self.clickable_in(window, view, &tree);
        if keep {
            self.listing = Some((key, text.clone(), self.elements.clone(), Instant::now()));
        }
        if cut {
            let text = text.get_or_insert_default();
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("(Not all elements were read. ui_tree with find searches them all.)");
        }
        Ok(text)
    }

    /// `list_clickable`, from the window's tree.
    fn clickable_in(&mut self, window: u64, view: View, tree: &UiNode) -> Option<String> {
        self.index_tree(window, tree);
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
            return None;
        }
        let mut text = format!("Clickable here, by id or by point:\n{}", lines.join("\n"));
        if more > 0 {
            text.push_str(&format!(
                "\n({more} more not listed. ui_tree with find searches them all.)"
            ));
        }
        Some(text)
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
                    "- window_id {}: \"{}\" ({}, {}x{}{}{})",
                    w.id,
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
    fn done(&mut self, what: String, args: &Value) -> DesktopReply {
        if self.batching {
            return DesktopReply::ok(what);
        }
        let look = self.looks_at(args).unwrap_or_default();
        let settled = self.settle(&look);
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
        let aim = self.aim(args)?;
        self.act(&action, aim)?;
        Ok(self.done(format!("Did a {}", action.describe()), args))
    }

    /// Moves the pointer without pressing anything, so a tooltip or a hover menu can
    /// show. It is a pointer action and is checked against the approved windows like a
    /// click is.
    fn hover(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let (x, y) = self.target(args)?;
        let aim = self.aim(args)?;
        self.act(&Action::MouseMove { x, y }, aim)?;
        Ok(self.done(format!("Moved the pointer to ({x}, {y})"), args))
    }

    /// Brings an approved window to the front and gives it keyboard focus, which is what
    /// a person does by clicking its title bar. Keys then go to it without a click.
    fn focus(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let window = self.pick(&Which::of(args)?)?;
        self.invalidate_probe();
        self.guard.focus(window.id)?;
        Ok(self.done(format!("Brought \"{}\" to the front", window.title), args))
    }

    /// `wait_for_screen`: for a still window, or for what the call names.
    fn wait_tool(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let which = Which::of(args)?;
        let until = self.until(args, &which)?;
        let default = if until.is_some() {
            WAIT_FOR_CONDITION
        } else {
            WAIT_FOR_SCREEN
        };
        let timeout = int_arg(args, "timeout_ms").map_or(default, |ms| {
            Duration::from_millis(ms.clamp(WAIT_LIMITS_MS.0, WAIT_LIMITS_MS.1) as u64)
        });
        let Some(until) = until else {
            let look = self.looks_at(args)?;
            let waited = self.wait_for_screen(&look, timeout, false);
            if let Err(ControlError::Timeout(_)) = &waited {
                self.late = Some(LateListing::Brief);
            }
            return waited;
        };
        let start = Instant::now();
        let mut last = None;
        self.read_by = Some(ReadBy {
            deadline: start + timeout,
            read: false,
        });
        let waited = self.watch_until(&which, &until, start, timeout, &mut last);
        self.read_by = None;
        if waited.is_err() {
            self.settled = last.map(Seen::new);
            // A zoom is of the window the last screenshot showed, which need not be the
            // one that was waited on.
            let look = self.looks_at(args)?;
            if let (Some(seen), Which::Id(id)) = (&self.settled, &look)
                && look != which
                && seen.target() != Some(*id)
                && let Ok(seen) = self.see(&look, true)
            {
                self.settled = Some(seen);
            }
        }
        self.spent.settling += start.elapsed();
        let happened = waited?;
        // What was waited for is often still being drawn, so the picture is of the window
        // once it has settled.
        Ok(self.done(
            format!(
                "{happened} after {:.1} seconds",
                start.elapsed().as_secs_f64()
            ),
            args,
        ))
    }

    /// What a `wait_for_screen` call waits for besides a still window, or None.
    fn until(&mut self, args: &Value, which: &Which) -> Result<Option<Until>, ControlError> {
        let text = str_arg(args, "text").map(plain);
        let element = str_arg(args, "element").map(str::to_lowercase);
        if let Some(e) = &element
            && e.strip_prefix('e')
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        {
            return Err(ControlError::Failed(format!(
                "`{e}` is the id of an element that was already listed. To wait for one, give its name or role, such as \"Continue\""
            )));
        }
        let region = match rect_arg(args, "region")? {
            None => None,
            Some(wanted) => {
                let view = self.view.ok_or_else(|| {
                    ControlError::Failed(
                        "take a screenshot first, so the region has something to refer to".into(),
                    )
                })?;
                self.viewed_window(view, which)?;
                let inside = wanted
                    .intersect(&Rect::new(0, 0, view.width, view.height))
                    .ok_or_else(|| outside(wanted, view))?;
                Some((inside, view))
            }
        };
        let any = text.is_some() || element.is_some() || region.is_some();
        Ok(any.then_some(Until {
            text,
            element,
            region,
        }))
    }

    /// Looks until one of the conditions holds, and says which. A window that cannot be
    /// read at the start is reported at once, and later when it fails twice in a row,
    /// since a window that is being replaced can be gone for a moment. `last` is left with
    /// the last frame there was, for a reply that has to say it did not come.
    fn watch_until(
        &mut self,
        which: &Which,
        until: &Until,
        start: Instant,
        timeout: Duration,
        last: &mut LastFrame,
    ) -> Result<String, ControlError> {
        let mut watch = Watch {
            deadline: start + timeout,
            reads: Vec::new(),
            unread: None,
            tree_took: Duration::ZERO,
        };
        let mut first = true;
        let mut failed = None;
        let mut last_look = false;
        loop {
            let looked = Instant::now();
            let capturing = self.spent.capturing;
            match self.happened(which, until, &mut watch, last) {
                Ok(Some(what)) => return Ok(what),
                Ok(None) => failed = None,
                Err(e) if first || failed.is_some() || e == ControlError::Stopped => {
                    return Err(e);
                }
                Err(e) => failed = Some(e),
            }
            first = false;
            let left = watch.left();
            // The next look is to be over by the deadline, with the reading if there is
            // time for as much as this one did, and otherwise just the capture.
            let capture = self.spent.capturing - capturing;
            let look = Some(looked.elapsed()).filter(|look| *look < left);
            let spare = left.saturating_sub(look.unwrap_or(capture));
            if (last_look && left < WAIT_POLL) || spare.is_zero() {
                self.late = Some(if watch.tree_took > LATE_LISTING * 2 {
                    LateListing::Skip
                } else {
                    LateListing::Brief
                });
                // That the window could not be read says more than that time ran out.
                if let Some(why) = failed {
                    return Err(why);
                }
                let unread = watch.unread.map_or_else(String::new, |why| {
                    format!(" Text drawn on the screen could not be read: {why}.")
                });
                return Err(ControlError::Timeout(format!(
                    "{} did not come within {} seconds.{unread} Take a screenshot to see what the window shows",
                    until.describe(),
                    timeout.as_secs_f64()
                )));
            }
            last_look = spare < WAIT_POLL;
            std::thread::sleep(WAIT_POLL.min(spare));
        }
    }

    /// One look at what is being waited for: what happened, or None while nothing has.
    /// `last` is left with the frame this look took of the window.
    fn happened(
        &mut self,
        which: &Which,
        until: &Until,
        watch: &mut Watch,
        last: &mut LastFrame,
    ) -> Result<Option<String>, ControlError> {
        if let Some((region, view)) = until.region
            && until.text.is_none()
            && until.element.is_none()
        {
            let window = view
                .window
                .map(|id| self.guard.window_by_id(id))
                .transpose()?;
            let target = window
                .as_ref()
                .map_or(CaptureTarget::Desktop, |w| CaptureTarget::Window(w.id));
            let capture = self.take_frame(&target, true)?;
            let changed = self.region_changed(region, &capture.frame);
            *last = Some((capture, window));
            return Ok(changed.then(|| {
                format!(
                    "The region from ({}, {}) to ({}, {}) changed",
                    region.x,
                    region.y,
                    region.right(),
                    region.bottom()
                )
            }));
        }
        let (part, viewed) = match until.region {
            Some((region, view)) => (Some(self.desktop_part(region, view)?), view.window),
            None => (None, None),
        };
        let window = match viewed {
            Some(id) => self.guard.window_by_id(id)?,
            None => self.pick(which)?,
        };
        // What is waited for may come in a dialog the window opens. A region is of the
        // window itself.
        let dialog = if *which == Which::Front || part.is_some() {
            None
        } else {
            self.guard.front_dialog(window.id)?
        };
        for id in std::iter::once(window.id).chain(dialog) {
            if id != window.id && watch.left().is_zero() {
                break;
            }
            let capture = self.take_frame(&CaptureTarget::Window(id), true)?;
            // Only what is looked at counts as changed.
            let area = capture.area;
            let pixels = part
                .map(|p| Rect::new(p.x - area.x, p.y - area.y, p.width, p.height))
                .and_then(|local| capture.frame.crop(local).ok())
                .map_or_else(|| capture.frame.pixel_key(), |piece| piece.pixel_key());
            let known = watch
                .reads
                .iter()
                .any(|(w, p, at)| *w == id && *p == pixels && at.elapsed() < WAIT_REREAD);
            let found = if known {
                Ok(None)
            } else {
                watch.reads.retain(|(w, ..)| *w != id);
                watch.reads.push((id, pixels, Instant::now()));
                self.found_in(id, &capture, part, until, watch)
            };
            if id == window.id {
                *last = Some((capture, Some(window.clone())));
            }
            if let Some(found) = found? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    /// Whether a captured window shows the text or has the element being waited for, in
    /// the `part` of the desktop it is to be in, if any. The window's elements are kept
    /// when it does, so the next action can name what was found.
    fn found_in(
        &mut self,
        window: u64,
        capture: &Capture,
        part: Option<Rect>,
        until: &Until,
        watch: &mut Watch,
    ) -> Result<Option<String>, ControlError> {
        // Read as deep as for a screenshot, so elements get the same ids.
        let limits = TreeLimits {
            max_value_chars: TreeLimits::default().max_value_chars,
            ..LISTING_LIMITS
        };
        // A slow tree leaves time to read the text off the screen instead.
        let time = match until.text {
            Some(_) => watch.left() / 2,
            None => watch.left(),
        };
        let too_slow = time.is_zero() || watch.tree_took > time;
        let read = (!too_slow).then(|| {
            let asked = Instant::now();
            let read = self.guard.ui_tree_within(window, limits, time);
            watch.tree_took = asked.elapsed();
            read
        });
        let tree = match read {
            None => None,
            Some(Ok(tree)) => Some(tree),
            // Text can still be read off the screen.
            Some(Err(e)) if e != ControlError::Stopped && until.text.is_some() => {
                watch.unread = Some(e);
                None
            }
            Some(Err(e)) => return Err(e),
        };
        let found = self.found_with(window, capture, part, until, watch, tree.as_ref());
        if let Some(tree) = tree {
            self.waited_tree = Some(WaitedTree {
                window,
                pixels: capture.frame.pixel_key(),
                area: capture.area,
                tree,
            });
        }
        found
    }

    /// `found_in`, with the window's tree if it could be read.
    fn found_with(
        &mut self,
        window: u64,
        capture: &Capture,
        part: Option<Rect>,
        until: &Until,
        watch: &mut Watch,
        tree: Option<&UiNode>,
    ) -> Result<Option<String>, ControlError> {
        if let Some(tree) = tree {
            let there = |b: Rect| !b.is_empty() && part.is_none_or(|p| b.intersect(&p).is_some());
            // The window itself is left out: its title is not what it shows.
            let nodes = || {
                tree.walk()
                    .into_iter()
                    .skip(1)
                    .map(|(_, node)| node)
                    .filter(|n| n.bounds.is_some_and(there))
            };
            let element = until.element.as_ref().and_then(|e| {
                nodes()
                    .find(|n| n.name.to_lowercase() == *e || n.role == *e)
                    .or_else(|| nodes().find(|n| n.name.to_lowercase().contains(e.as_str())))
            });
            let shown = until.text.as_ref().and_then(|t| {
                nodes().find(|n| {
                    plain(&n.name).contains(t.as_str())
                        || n.value
                            .as_deref()
                            .is_some_and(|v| plain(v).contains(t.as_str()))
                })
            });
            let found = match (element, shown, &until.text) {
                (Some(node), ..) => Some(format!("Found {}", describe_node(node))),
                (None, Some(node), Some(text)) => Some(format!(
                    "Found the text \"{text}\" in {}",
                    describe_node(node)
                )),
                _ => None,
            };
            if found.is_some() {
                self.index_tree(window, tree);
                return Ok(found);
            }
        }
        // As in ui_tree, text on the screen counts as an element where there are few others.
        let element = until
            .element
            .as_ref()
            .filter(|_| tree.is_some_and(draws_itself));
        if until.text.is_none() && element.is_none() {
            return Ok(None);
        }
        let read = match part {
            Some(part) => self.text_in_part(capture, part),
            None => self.changed_text(window, capture),
        };
        let in_lines = |lines: &[TextLine]| {
            until.text.iter().chain(element).find(|wanted| {
                lines
                    .iter()
                    .any(|l| plain(&l.text).contains(wanted.as_str()))
            })
        };
        let kept_only = |text: &ScreenText| {
            let pieced = text.pieced.as_ref();
            pieced.is_some_and(|read| in_lines(read).is_none())
        };
        let read = match read {
            Ok(lines)
                if part.is_none()
                    && in_lines(&lines).is_some()
                    && self.text.as_ref().is_some_and(kept_only) =>
            {
                self.all_text(window, capture)
            }
            read => read,
        };
        let lines = match read {
            Ok(lines) => lines,
            Err(ControlError::Stopped) => return Err(ControlError::Stopped),
            // Text was read before, only not once more at the very end.
            Err(ControlError::Timeout(_)) if self.read_by.is_some_and(|by| by.read) => {
                return Ok(None);
            }
            Err(e) => {
                watch.unread = Some(e);
                return Ok(None);
            }
        };
        watch.unread = None;
        let found = in_lines(&lines);
        let Some(found) = found else {
            return Ok(None);
        };
        match tree {
            Some(tree) => self.index_tree(window, tree),
            None => self.elements.clear(),
        }
        for line in &lines {
            self.add_text(window, line);
        }
        Ok(Some(format!("Found the text \"{found}\" on the screen")))
    }

    /// Reads text off a capture, or the `part` of it. During a wait this fails with a
    /// timeout when there is no time for it.
    fn text_off(
        &mut self,
        capture: &Capture,
        part: Option<Rect>,
    ) -> Result<Vec<TextLine>, ControlError> {
        let read = part.map_or(Some(capture.area), |p| p.intersect(&capture.area));
        let pixels = read.map_or(0.0, |r| f64::from(r.width) * f64::from(r.height));
        if let Some(by) = self.read_by {
            let left = by.deadline.saturating_duration_since(Instant::now());
            let needs = if by.read {
                pixels * self.read_pace
            } else {
                0.0
            };
            if left.is_zero() || needs > left.as_secs_f64() {
                return Err(ControlError::Timeout(
                    "there was no time left to read it".into(),
                ));
            }
        }
        let started = Instant::now();
        let lines = self.guard.text_of(capture, part)?;
        if let Some(by) = &mut self.read_by {
            by.read = true;
        }
        if pixels > 0.0 {
            // One read answered from what the backend kept does not make the next quick.
            let pace = started.elapsed().as_secs_f64() / pixels;
            self.read_pace = pace.max(self.read_pace / 2.0);
        }
        Ok(lines)
    }

    /// The text in one part of a captured window, a rectangle of the desktop. Only that
    /// part is read, with some room around it.
    fn text_in_part(
        &mut self,
        capture: &Capture,
        part: Rect,
    ) -> Result<Vec<TextLine>, ControlError> {
        let room = |size: u32| TEXT_MARGIN.max((TEXT_LEAST - size as i32 + 1) / 2);
        let (across, down) = (room(part.width), room(part.height));
        let roomy = Rect::new(
            part.x - across,
            part.y - down,
            part.width + 2 * across as u32,
            part.height + 2 * down as u32,
        );
        let mut lines = self.text_off(capture, Some(roomy))?;
        lines.retain(|l| {
            let (x, y) = l.bounds.center();
            part.contains(x, y)
        });
        Ok(lines)
    }

    /// Every line of text in a captured window, reading only the rows that changed since
    /// its text was last read.
    fn changed_text(
        &mut self,
        window: u64,
        capture: &Capture,
    ) -> Result<Vec<TextLine>, ControlError> {
        let area = capture.area;
        let rows = row_keys(&capture.frame);
        let kept = self
            .text
            .take()
            .filter(|t| t.window == window && t.area == area && t.rows.len() == rows.len());
        if let Some(mut text) = kept
            && let Some(parts) = text.stale_parts(&rows)
        {
            if !parts.is_empty() {
                let mut pieced = Vec::new();
                for (top, bottom) in parts {
                    let part = Rect::new(area.x, top, area.width, (bottom - top) as u32);
                    let read = self.text_off(capture, Some(part))?;
                    pieced.extend(read.iter().cloned());
                    text.add(read);
                }
                text.pieced = Some(pieced);
            }
            text.rows = rows;
            let lines = text.lines.clone();
            self.text = Some(text);
            return Ok(lines);
        }
        self.all_text(window, capture)
    }

    /// Every line of text in a captured window as one read of all of it gives them, which
    /// is not repeated while the window looks the same.
    fn whole_text(
        &mut self,
        window: u64,
        capture: &Capture,
    ) -> Result<Vec<TextLine>, ControlError> {
        if let Some(text) = &self.text
            && text.window == window
            && text.area == capture.area
            && text.pieced.is_none()
            && text.rows == row_keys(&capture.frame)
        {
            return Ok(text.lines.clone());
        }
        self.all_text(window, capture)
    }

    /// Every line of text in a captured window, read as one picture.
    fn all_text(&mut self, window: u64, capture: &Capture) -> Result<Vec<TextLine>, ControlError> {
        let lines = self.text_off(capture, None)?;
        self.text = Some(ScreenText {
            window,
            area: capture.area,
            rows: row_keys(&capture.frame),
            lines: lines.clone(),
            pieced: None,
        });
        Ok(lines)
    }

    /// Whether part of the window looks different from when the model last saw it.
    /// `region` is in the screenshot's pixels, and so is the comparison.
    fn region_changed(&self, region: Rect, now: &Frame) -> bool {
        let (max_w, max_h) = self.settings.max_image;
        let (now, _) = now.fit_within(max_w, max_h);
        let Some(before) = &self.shown else {
            return true;
        };
        if (now.width, now.height) != (before.width, before.height) {
            return true;
        }
        let (Ok(before), Ok(now)) = (before.crop(region), now.crop(region)) else {
            return true;
        };
        let pixels = f64::from(now.width) * f64::from(now.height);
        let moved = pixel_diff(&before, &now, REGION_TOLERANCE).unwrap_or(1.0) * pixels;
        moved >= REGION_PIXELS.min((pixels / 10.0).max(1.0))
    }

    /// Lists a line of text read off the screen as an element, and gives its label.
    fn add_text(&mut self, window: u64, line: &TextLine) -> String {
        let label = format!(
            "text \"{}\" (read off the screen)",
            flatten(&line.text, 120)
        );
        self.elements.push(Element {
            window,
            bounds: Some(line.bounds),
            label: label.clone(),
            role: "text".into(),
            name: line.text.clone(),
        });
        label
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
        which: &Which,
        timeout: Duration,
        patient: bool,
    ) -> Result<DesktopReply, ControlError> {
        let start = Instant::now();
        let waited = self.watch(which, start, timeout, patient);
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
        which: &Which,
        start: Instant,
        timeout: Duration,
        patient: bool,
    ) -> Result<Duration, ControlError> {
        let mut last: Option<Seen> = None;
        let mut still_since = start;
        // Looks in a row that could be compared, and whether there is time for no more.
        let mut looks = 0;
        let mut last_look = false;
        loop {
            let looked = Instant::now();
            let error = match self.see(which, true) {
                Ok(seen) => {
                    if !last.as_ref().is_some_and(|l| l.same_as(&seen)) {
                        still_since = Instant::now();
                    }
                    self.last_hash = Some(seen.hash.clone());
                    last = Some(seen);
                    looks += 1;
                    None
                }
                Err(e) if !patient || e == ControlError::Stopped => {
                    self.settled = last;
                    return Err(e);
                }
                Err(e) => {
                    last = None;
                    looks = 0;
                    Some(e)
                }
            };
            let still_for = still_since.elapsed();
            if last.is_some() && still_for >= WAIT_POLL {
                self.note_settled(which, last, true);
                return Ok(still_for);
            }
            let left = timeout.saturating_sub(start.elapsed());
            // The next look is to be over by the deadline. With only one so far it is
            // enough that it starts before, as long as it can still show the window still.
            let spare = match looks {
                0 | 1 if left <= WAIT_POLL => Duration::ZERO,
                0 | 1 => left,
                _ => left.saturating_sub(looked.elapsed()),
            };
            if (last_look && left < WAIT_POLL) || spare.is_zero() {
                let moving = self.moving;
                self.note_settled(which, last, false);
                let seconds = timeout.as_secs_f64();
                let why = if looks > 1 {
                    format!("the screen was still changing after {seconds} seconds")
                } else {
                    // One look does not say that anything moves.
                    self.moving = moving;
                    format!(
                        "there was time to look at the screen only once in {seconds} seconds, which does not tell whether it is still"
                    )
                };
                return Err(error.unwrap_or_else(|| {
                    ControlError::Timeout(format!("{why}. Take a screenshot to see what it shows"))
                }));
            }
            last_look = spare < WAIT_POLL;
            std::thread::sleep(WAIT_POLL.min(spare));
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
            let aim = self.aim(args)?;
            self.act(
                &Action::Click {
                    x,
                    y,
                    button: MouseButton::Left,
                    count: 1,
                },
                aim,
            )?;
            std::thread::sleep(FOCUS_WAIT);
            window
        } else {
            self.pick(&Which::of(args)?)?.id
        };
        let action = Action::TypeText {
            text: text.to_string(),
        };
        self.act(&action, Some(window))?;
        Ok(self.done(format!("Typed {} characters", text.chars().count()), args))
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
        let window = self.pick(&Which::of(args)?)?.id;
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
        Ok(self.done(what, args))
    }

    fn scroll(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let (x, y) = match self.target(args) {
            Ok(p) => p,
            Err(_) if args.get("x").is_none() && args.get("element").is_none() => {
                // No point given: scroll in the middle of the window, or of the part of it
                // on the chosen monitor.
                let bounds = self.pick(&Which::of(args)?)?.bounds;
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
        let aim = self.aim(args)?;
        self.act(&action, aim)?;
        Ok(self.done(format!("Scrolled {dy} down and {dx} right"), args))
    }

    fn drag(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let get =
            |k| int_arg(args, k).ok_or_else(|| ControlError::Failed(format!("drag needs {k}")));
        let (fx, fy, tx, ty) = (get("from_x")?, get("from_y")?, get("to_x")?, get("to_y")?);
        let (from_x, from_y) = self.map_point(fx, fy)?;
        let (to_x, to_y) = self.map_point(tx, ty)?;
        let aim = self.aim(args)?;
        self.act(
            &Action::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
            },
            aim,
        )?;
        Ok(self.done("Dragged".into(), args))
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
        // The window is settled on once, so a title that a step changes still means it.
        let asked = Which::of(args)?;
        let window = match &asked {
            Which::Front => Which::Front,
            named => Which::Id(self.pick(named)?.id),
        };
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
                // The steps before it were done, so what they led to is shown.
                if index > 0 && self.settled.is_none() {
                    self.settle(&window);
                }
                return Err(ControlError::Failed(format!(
                    "step {} names `{tool}`, which desktop_batch cannot run. It takes click, type_text, press_key, scroll, drag, hover, focus_window, and wait_for_screen",
                    index + 1
                )));
            }
            // The step before may have opened a menu or a dialog; this one should find it.
            if index > 0 && tool != WAIT_TOOL && !self.is_settled(&window) {
                self.settle(&window);
            }
            let arguments = self.step_arguments(tool, arguments, &asked, &window);
            let reply = self.call(tool, &arguments);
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
        // One that failed has left the last frame there was, which shows why, unless a zoom
        // is to be cut from another window.
        let (look, zoomed) = match self.looks_at(args)? {
            named if named == asked => (window, false),
            viewed => (viewed, true),
        };
        let kept = stopped.is_some() && !zoomed && self.settled.is_some();
        if !kept
            && !self.is_settled(&look)
            && let Some(hash) = self.settle(&look)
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

    /// A batch step's arguments, with the batch's window where the step names none. Keys
    /// go to a dialog that window has opened when it is in front, as a person's would.
    /// A pointer step is held to the window only when the batch gave its exact id.
    fn step_arguments(
        &mut self,
        tool: &str,
        given: &Value,
        asked: &Which,
        window: &Which,
    ) -> Value {
        let mut out = given.clone();
        let Which::Id(id) = *window else {
            return out;
        };
        if !matches!(Which::of(given), Ok(Which::Front)) {
            return out;
        }
        let to = match tool {
            KEY_TOOL => self.guard.front_dialog(id).ok().flatten().unwrap_or(id),
            TYPE_TOOL if str_arg(given, "element").is_none() => {
                self.guard.front_dialog(id).ok().flatten().unwrap_or(id)
            }
            FOCUS_TOOL | WAIT_TOOL => id,
            _ if matches!(asked, Which::Id(_)) => id,
            _ => return out,
        };
        if let Some(fields) = out.as_object_mut() {
            fields.insert("window_id".into(), json!(to));
        }
        out
    }

    fn close(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let window = self.pick(&Which::of(args)?)?;
        self.invalidate_probe();
        self.guard.close_window(window.id)?;
        Ok(self.done(format!("Asked \"{}\" to close", window.title), args))
    }

    fn ui_tree(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let which = Which::of(args)?;
        let mut part = None;
        let mut viewed = None;
        if let Some(wanted) = rect_arg(args, "region")? {
            let view = self.view.ok_or_else(|| {
                ControlError::Failed(
                    "take a screenshot first, so the region has something to refer to".into(),
                )
            })?;
            viewed = self.viewed_window(view, &which)?;
            part = Some(self.desktop_part(wanted, view)?);
        }
        let window = match viewed {
            Some(window) => window,
            None => self.pick(&which)?,
        };
        // Looked at first: reading the tree can take longer than this frame is good for.
        let left = self
            .left
            .take()
            .filter(|(seen, at)| {
                at.elapsed() < PROBE_REUSE
                    && seen
                        .window
                        .as_ref()
                        .is_some_and(|w| w.id == window.id && w.bounds == window.bounds)
            })
            .map(|(seen, _)| seen.capture);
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
        let want_text =
            args.get("read_text").and_then(Value::as_bool) == Some(true) || draws_itself(&tree);
        let mut read = 0usize;
        let mut read_note = None;
        let screen_text = if want_text {
            let capture = match left {
                Some(capture) => Ok(capture),
                None => self.take_frame(&CaptureTarget::Window(window.id), false),
            };
            let found = capture.and_then(|capture| match part {
                Some(part) => self.text_in_part(&capture, part),
                None => self.whole_text(window.id, &capture),
            });
            match found {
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
            let elsewhere =
                part.is_some_and(|part| node.bounds.is_none_or(|b| b.intersect(&part).is_none()));
            if !matches || elsewhere || (find.is_none() && filler && depth > 0) {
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
            let label = self.add_text(window.id, &line);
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
        #[cfg(not(test))]
        let child = launch_browser(&url, &profile)?;
        // A test can stand in for the browser, so none opens on the real screen.
        #[cfg(test)]
        let child = match tests::BROWSER.take() {
            Some(launch) => launch(&url, &profile)?,
            None => launch_browser(&url, &profile)?,
        };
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
                        "Opened {url} in a browser window titled \"{title}\" (window_id {}). It is approved for this run. Take a screenshot to look at it.",
                        w.id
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
    /// inside the working directory may be started this way, except on a paired desktop
    /// whose session configured an installed game: that program, or one in its game
    /// folder, starts in place on the paired machine.
    fn open_app(&mut self, args: &Value) -> Result<DesktopReply, ControlError> {
        let raw = str_arg(args, "path").unwrap_or("");
        let arguments: Vec<String> = args
            .get("args")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        // The game the session configured as installed on the paired machine starts in
        // place there. The guard and the paired machine both check the path; every other
        // path is a program from the working directory.
        if self.guard.installed_target().is_some_and(|t| t.covers(raw)) {
            let pid = self.guard.launch_installed(raw.trim(), &arguments)?;
            self.remote_apps.push(pid);
            return self.await_app_window(Path::new(raw.trim()), pid, true);
        }
        let path = app_path(raw, &self.workdir).map_err(ControlError::Failed)?;
        // A paired desktop on another machine copies the program over and starts it
        // there; a desktop on this machine leaves that to us.
        match self.guard.launch_program(&path, &arguments) {
            Ok(pid) => {
                self.remote_apps.push(pid);
                return self.await_app_window(&path, pid, true);
            }
            Err(ControlError::Unsupported(_)) => {}
            Err(e) => return Err(e),
        }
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
        self.await_app_window(&path, pid, false)
    }

    /// Waits for the first window of the program `open_app` started as `pid`, approved
    /// already, and shows it. On a paired desktop (`remote`) the program runs on the other
    /// machine, and its window is approved there too so input can reach it.
    fn await_app_window(
        &mut self,
        path: &Path,
        pid: u32,
        remote: bool,
    ) -> Result<DesktopReply, ControlError> {
        let deadline = Instant::now() + APP_WINDOW_WAIT;
        let place = if remote { " on the paired machine" } else { "" };
        loop {
            let found = self
                .guard
                .approved_windows()?
                .into_iter()
                .find(|w| w.process_id == pid);
            if let Some(w) = found {
                let title = w.title.clone();
                let mut content = format!(
                    "Started {}{place} and its window \"{title}\" is approved for this run. Name it with window_id: {} in other desktop tools. It is closed when the run ends.",
                    path.display(),
                    w.id
                );
                if remote && let Err(e) = self.guard.approve_launched(w.id) {
                    content.push_str(&format!(
                        " The paired machine did not take the approval, so clicks and keys there may be refused: {e}"
                    ));
                }
                let mut reply = DesktopReply {
                    ok: true,
                    content,
                    image: None,
                    extra: json!({"app_pid": pid, "app": path.display().to_string(), "remote": remote}),
                };
                let _ = self.wait_for_screen(&Which::Id(w.id), WAIT_FOR_SCREEN, true);
                self.look_after(&mut reply, None);
                return Ok(reply);
            }
            let exited = if remote {
                None
            } else {
                self.apps
                    .last_mut()
                    .and_then(|c| c.try_wait().ok().flatten())
            };
            if let Some(status) = exited {
                return Err(ControlError::Failed(format!(
                    "{} exited ({status}) before it showed a window. If it hands off to another program, that program's windows are not approved",
                    path.display()
                )));
            }
            if Instant::now() > deadline {
                return Err(ControlError::Failed(format!(
                    "{} started{place} but showed no window within {} seconds. It keeps running until the run ends; list_windows shows whether a window came later",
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
        for pid in std::mem::take(&mut self.remote_apps) {
            let _ = self.guard.end_program(pid);
        }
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

/// What a model is told when the screen is a paired desktop on another machine: a
/// program that is not running there yet is started with open_app, not reported as a
/// blocker.
fn paired_prompt(control: bool, images: bool, installed: Option<&InstalledTarget>) -> String {
    let mut text = String::from(
        "\nThe screen is a paired desktop on another machine. If the program the task names is not running there, that is not a blocker: first list_windows to see whether its window is open; if it is not, start it with open_app {\"path\": \"...\"}, which copies a program from the working directory to that machine, starts it there, approves its window, and shows it to you. Then use screenshot and ui_tree to find what you need",
    );
    text.push_str(if control {
        ", and click, type_text, press_key, and desktop_batch to use it, with the window_id open_app gave."
    } else {
        "; mouse and keyboard control is off, so you can only look at it."
    });
    text.push_str(if images {
        " Once it runs, read text in its interface with ui_tree, and check what it draws itself, such as a game scene or an overlay, with record_screen: the paired machine times the four frames, so they show motion and flicker truly."
    } else {
        " Once it runs, read text in its interface with ui_tree."
    });
    match installed.map(crate::delegate::installed_programs) {
        Some(programs) => text.push_str(&format!(" The game is already installed on the paired machine: open_app with {programs} starts it in place there, without copying anything, and approves its window. Any other program open_app starts must be inside the working directory. Other programs installed on the paired machine cannot be started from here: say so, with what you saw in list_windows, rather than guessing or driving the screen from a script.")),
        None => text.push_str(" open_app starts only programs inside the working directory, so build or fetch the program there first. A program that is only installed on the paired machine cannot be started from here: say so, with what you saw in list_windows, rather than guessing or driving the screen from a script."),
    }
    text
}

/// The installed game a run's workbench settings configured on the paired machine, or
/// `None` when they name neither its program nor its folder.
pub fn installed_target_of(
    settings: &makingrest_wbcore::WorkbenchSettings,
) -> Option<InstalledTarget> {
    let clean = |s: &Option<String>| {
        s.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    let target = InstalledTarget {
        exe: clean(&settings.remote_target_exe),
        dir: clean(&settings.remote_game_dir),
    };
    (target.exe.is_some() || target.dir.is_some()).then_some(target)
}

fn outside(region: Rect, view: View) -> ControlError {
    ControlError::Failed(format!(
        "the region {region} is outside the last screenshot, which is {}x{}",
        view.width, view.height
    ))
}

/// Whether a call wants to be shown what it did, which it does unless it says not to.
fn wants_look(args: &Value) -> bool {
    args.get("look").and_then(Value::as_bool) != Some(false)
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

fn save_shot(path: &Path, bytes: &[u8]) -> Result<(), ControlError> {
    let fail = |e| ControlError::Failed(format!("could not save the screenshot: {e}"));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(fail)?;
    }
    std::fs::write(path, bytes).map_err(fail)
}

/// Frames in one picture, two to a row, from left to right and then top to bottom. Every
/// cell is as large as the largest frame, with a smaller one in the middle of it on black.
fn contact_sheet(frames: &[Frame]) -> Frame {
    let cell_w = frames.iter().map(|f| f.width).max().unwrap_or(0) as usize;
    let cell_h = frames.iter().map(|f| f.height).max().unwrap_or(0) as usize;
    let rows = frames.len().div_ceil(2);
    let mut sheet = Frame::solid((cell_w * 2) as u32, (cell_h * rows) as u32, [0, 0, 0, 255]);
    let stride = cell_w * 2 * 4;
    for (i, frame) in frames.iter().enumerate().filter(|(_, f)| !f.is_empty()) {
        let (width, height) = (frame.width as usize, frame.height as usize);
        let left = (i % 2) * cell_w + (cell_w - width) / 2;
        let top = (i / 2) * cell_h + (cell_h - height) / 2;
        for (y, line) in frame.rgba.chunks_exact(width * 4).enumerate() {
            let start = (top + y) * stride + left * 4;
            sheet.rgba[start..start + line.len()].copy_from_slice(line);
        }
    }
    sheet
}

#[cfg(test)]
mod tests {
    use super::*;
    use makingrest_control::{FakeDesktop, FakeWindow};
    use std::cell::Cell;

    type LaunchBrowser = Box<dyn FnOnce(&str, &Path) -> Result<Child, ControlError>>;

    thread_local! {
        /// What the next `open_browser` on this test's thread starts instead of a browser.
        pub(super) static BROWSER: Cell<Option<LaunchBrowser>> = const { Cell::new(None) };
    }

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
        assert_eq!(act.specs().len(), 16);
        for s in [&look, &act] {
            assert!(s.specs().iter().any(|t| t.name == "record_screen"));
            assert!(s.handles("record_screen"));
            assert!(s.prompt().contains("record_screen"));
        }
        assert!(!DesktopSession::is_action("record_screen"));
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

    /// The drags that reached the desktop, without the pointer moves that lead to them.
    fn drags(fake: &FakeDesktop) -> Vec<Action> {
        fake.actions()
            .into_iter()
            .filter(|a| matches!(a, Action::Drag { .. }))
            .collect()
    }

    #[test]
    fn a_drag_reaches_the_desktop_with_both_ends_mapped() {
        let (mut s, fake, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        let drag = s.call(
            "drag",
            &json!({"from_x": 20, "from_y": 50, "to_x": 220, "to_y": 180}),
        );
        assert!(drag.ok, "{}", drag.content);
        assert!(drag.content.contains("Dragged"), "{}", drag.content);
        // The window's corner is at 100, 100 on the desktop.
        let expected = Action::Drag {
            from_x: 120,
            from_y: 150,
            to_x: 320,
            to_y: 280,
        };
        assert_eq!(drags(&fake), vec![expected.clone()]);

        // An end outside the picture is refused before anything is pressed.
        let outside = s.call(
            "drag",
            &json!({"from_x": 20, "from_y": 50, "to_x": 5000, "to_y": 180}),
        );
        assert!(!outside.ok, "{}", outside.content);
        assert_eq!(drags(&fake), vec![expected]);
    }

    #[test]
    fn a_batch_drags_on_the_desktop_in_order() {
        let (mut s, fake, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        let batch = s.call(
            "desktop_batch",
            &json!({"window_id": 1, "actions": [
                {"tool": "drag", "arguments": {"from_x": 20, "from_y": 50, "to_x": 220, "to_y": 180}},
                {"tool": "drag", "arguments": {"from_x": 220, "from_y": 180, "to_x": 30, "to_y": 60}},
            ]}),
        );
        assert!(batch.ok, "{}", batch.content);
        assert!(batch.content.contains("Did 2 actions"), "{}", batch.content);
        assert_eq!(
            drags(&fake),
            vec![
                Action::Drag {
                    from_x: 120,
                    from_y: 150,
                    to_x: 320,
                    to_y: 280,
                },
                Action::Drag {
                    from_x: 320,
                    from_y: 280,
                    to_x: 130,
                    to_y: 160,
                },
            ]
        );
    }

    #[test]
    fn open_browser_launches_the_url_and_approves_its_window() {
        let (mut s, fake, _dir) = session(true);
        let before = s.call("screenshot", &json!({"window_id": 9}));
        assert!(!before.ok, "{}", before.content);

        // A process that waits on its input stands in for the browser, and its window
        // shows on the fake desktop under the process id it really got.
        let mut desktop = fake.clone();
        BROWSER.set(Some(Box::new(move |url: &str, profile: &Path| {
            std::fs::create_dir_all(profile).unwrap();
            let child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "cat" })
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let mut window = FakeWindow::new(9, "Example Page", Rect::new(200, 500, 400, 300));
            window.info.process_id = child.id();
            desktop.launches(window);
            desktop.launch_program(profile, &[url.to_string()]).unwrap();
            Ok(child)
        })));
        let opened = s.call(
            "open_browser",
            &json!({"url": "https://example.com/page?q=1"}),
        );
        assert!(opened.ok, "{}", opened.content);
        assert!(
            opened.content.contains("\"Example Page\" (window_id 9)"),
            "{}",
            opened.content
        );
        assert_eq!(opened.extra["url"], json!("https://example.com/page?q=1"));

        // The launcher was given the url and a profile of the session's own.
        let launched = fake.launched();
        assert_eq!(launched.len(), 1);
        let (profile, args) = &launched[0];
        assert_eq!(profile, &s.screens.with_file_name("browser-profile-1"));
        assert_eq!(args, &["https://example.com/page?q=1".to_string()]);
        assert_eq!(s.browsers.len(), 1);
        assert_eq!(opened.extra["browser_pid"], json!(s.browsers[0].0.id()));

        // Only the browser's window was approved by it.
        let shot = s.call("screenshot", &json!({"window_id": 9}));
        assert!(shot.ok, "{}", shot.content);
        let typed = s.call("type_text", &json!({"text": "hello", "window_id": 9}));
        assert!(typed.ok, "{}", typed.content);
        assert_eq!(fake.text_of(9), "hello");
        assert!(!s.call("screenshot", &json!({"window_id": 2})).ok);

        s.shutdown();
        assert!(s.browsers.is_empty());
        assert!(!profile.exists());
    }

    /// Paints a capture one flat gray, darker or lighter by its number.
    fn numbered(capture: u32, frame: &mut Frame) {
        let shade = (capture * 40) as u8;
        let all = Rect::new(0, 0, frame.width, frame.height);
        frame.fill(all, [shade, shade, shade, 255]);
    }

    #[test]
    fn record_screen_shows_four_fresh_frames_in_order() {
        let (mut s, fake, _dir) = session(false);
        fake.draw_over(numbered);
        // A backend that keeps frames is still asked for a new one each time.
        fake.keep_frames(Duration::from_secs(60));
        let started = Instant::now();
        let reply = s.call("record_screen", &json!({"window": "helper"}));
        assert!(reply.ok, "{}", reply.content);
        assert!(started.elapsed() >= RECORD_EVERY * 3);
        assert_eq!(fake.captures(), 4);
        let times: Vec<u64> = serde_json::from_value(reply.extra["frames_at_ms"].clone()).unwrap();
        assert_eq!(times.len(), 4);
        for (i, at) in times.iter().enumerate() {
            assert!(*at >= 250 * i as u64, "{times:?}");
        }
        let image = reply.image.expect("an image for the model");
        assert!(image.data_url().starts_with("data:image/jpeg;base64,"));
        assert_eq!(image.path.extension().unwrap(), "jpg");
        assert_eq!(std::fs::read(&image.path).unwrap(), image.bytes);
        assert_eq!(s.last_file(), Some(image.path.as_path()));
        // The helper is 400x300, which fits a quarter of the largest picture as it is.
        let sheet = Frame::from_image_bytes(&image.bytes).unwrap();
        assert_eq!((sheet.width, sheet.height), (800, 600));
        let middles = [(200, 150), (600, 150), (200, 450), (600, 450)];
        for (i, (x, y)) in middles.into_iter().enumerate() {
            let shade = sheet.pixel(x, y).unwrap()[0];
            let wanted = (i as u8 + 1) * 40;
            assert!(shade.abs_diff(wanted) <= 3, "frame {i}: {shade}");
        }
    }

    #[test]
    fn record_screen_fits_the_largest_picture() {
        let (mut s, _, _dir) = session(false);
        s.settings.max_image = (400, 400);
        let reply = s.call("record_screen", &json!({}));
        assert!(reply.ok, "{}", reply.content);
        let sheet = Frame::from_image_bytes(&reply.image.unwrap().bytes).unwrap();
        assert_eq!((sheet.width, sheet.height), (400, 300));
        // A model without images is told where the picture is, and not shown it.
        s.set_images(false);
        assert!(!s.prompt().contains("record_screen"));
        let unseen = s.call("record_screen", &json!({}));
        assert!(unseen.ok && unseen.image.is_none());
        assert!(unseen.content.contains("does not take images"));
    }

    #[test]
    fn record_screen_leaves_clicks_on_the_last_screenshot() {
        for (mut s, fake, _dir) in [session(true), paired_session(true)] {
            s.settings.max_image = (200, 150);
            assert!(s.call("screenshot", &json!({})).ok);
            let (view, elements) = (s.view, s.elements.len());
            assert!(s.call("record_screen", &json!({})).ok);
            assert_eq!(fake.recordings(), u32::from(s.paired()));
            assert_eq!(s.view, view);
            assert_eq!(s.elements.len(), elements);
            // The screenshot was at half size, so its (50, 60) is 100 and 120 into the
            // window.
            let click = s.call("click", &json!({"x": 50, "y": 60}));
            assert!(click.ok, "{}", click.content);
            let press = fake
                .actions()
                .into_iter()
                .find(|a| matches!(a, Action::Click { .. }))
                .expect("a click reached the desktop");
            assert!(
                matches!(press, Action::Click { x: 200, y: 220, .. }),
                "{press:?}"
            );
        }
    }

    /// The shade in the middle of each of the four frames of a picture of a 400x300 window.
    fn shades(image: &ScreenImage) -> Vec<u8> {
        let sheet = Frame::from_image_bytes(&image.bytes).unwrap();
        assert_eq!((sheet.width, sheet.height), (800, 600));
        [(200, 150), (600, 150), (200, 450), (600, 450)]
            .into_iter()
            .map(|(x, y)| sheet.pixel(x, y).unwrap()[0])
            .collect()
    }

    #[test]
    fn record_screen_on_a_paired_desktop_is_one_recording_made_there() {
        // An agent that cannot record gives the same picture, one capture at a time.
        for can_record in [true, false] {
            let (mut s, fake, _dir) = paired_session(false);
            fake.draw_over(numbered);
            if !can_record {
                fake.refuse_recordings();
            }
            let reply = s.call("record_screen", &json!({}));
            assert!(reply.ok, "{}", reply.content);
            assert_eq!(fake.recordings(), u32::from(can_record));
            assert_eq!(fake.captures(), 4);
            assert_eq!(s.spent.captures, 4);
            let times: Vec<u64> =
                serde_json::from_value(reply.extra["frames_at_ms"].clone()).unwrap();
            assert_eq!(times.len(), 4);
            for (i, at) in times.iter().enumerate() {
                assert!(*at >= 250 * i as u64, "{times:?}");
            }
            for (i, shade) in shades(&reply.image.unwrap()).into_iter().enumerate() {
                let wanted = (i as u8 + 1) * 40;
                assert!(shade.abs_diff(wanted) <= 3, "frame {i}: {shade}");
            }
        }
    }

    #[test]
    fn a_paired_recording_stays_on_the_window_it_began_with() {
        let (mut s, fake, _dir) = paired_session(false);
        // Another approved window comes to the front halfway.
        fake.change_later(
            Duration::from_millis(350),
            FakeWindow::new(3, "Helper settings", Rect::new(700, 500, 200, 100)),
        );
        let reply = s.call("record_screen", &json!({}));
        assert!(reply.ok, "{}", reply.content);
        assert!(reply.content.contains("window_id 1"), "{}", reply.content);
        assert_eq!(reply.extra["area"], json!(Rect::new(100, 100, 400, 300)));
        assert_eq!(shades(&reply.image.unwrap()).len(), 4);
        // It did come to the front: a new recording is of that one.
        let next = s.call("record_screen", &json!({}));
        assert!(next.content.contains("window_id 3"), "{}", next.content);
    }

    #[test]
    fn a_paired_recording_keeps_to_approved_windows_and_stops() {
        let (mut s, fake, _dir) = paired_session(false);
        let other = s.call("record_screen", &json!({"window_id": 2}));
        assert!(other.refused(), "{}", other.content);
        assert_eq!((fake.recordings(), fake.captures()), (0, 0));

        let stop = s.stop_signal().clone();
        let person = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(350));
            stop.request();
        });
        let stopped = s.call("record_screen", &json!({}));
        person.join().unwrap();
        assert!(stopped.stopped(), "{}", stopped.content);
        assert!(fake.captures() < 4, "{}", fake.captures());
    }

    #[test]
    fn a_paired_recording_without_an_approved_window_fails_as_a_screenshot_does() {
        let fake = FakeDesktop::new(vec![FakeWindow::new(
            2,
            "Mail",
            Rect::new(600, 100, 400, 300),
        )])
        .paired();
        let dir = tempfile::tempdir().unwrap();
        let mut s = DesktopSession::new(
            Box::new(fake.clone()),
            DesktopSettings::new(Scope {
                approvals: vec![Approval::Title("helper".into())],
                ..Default::default()
            }),
            StopSignal::new(),
            dir.path().join("screens"),
            dir.path(),
            true,
        );
        let shot = s.call("screenshot", &json!({}));
        let recording = s.call("record_screen", &json!({}));
        assert!(!recording.ok && recording.image.is_none());
        assert_eq!(recording.content, shot.content);
        assert_eq!((fake.recordings(), fake.captures()), (0, 0));
    }

    /// A paired session of a DMA run, whose overlay is drawn on this machine: the game
    /// machine has the helper open, and this one the overlay over it.
    fn dma_session() -> (DesktopSession, FakeDesktop, FakeDesktop, tempfile::TempDir) {
        let (s, paired, dir) = paired_session(false);
        let here = FakeDesktop::new(vec![
            FakeWindow::new(9, "Notes", Rect::new(0, 0, 300, 200)),
            FakeWindow::new(5, "Helper overlay", Rect::new(100, 100, 400, 300)),
        ]);
        let s = s.with_overlay_screen(Box::new(here.clone()));
        (s, paired, here, dir)
    }

    #[test]
    fn a_dma_overlay_is_recorded_on_this_machine() {
        let (mut s, paired, here, _dir) = dma_session();
        assert!(s.overlay_here());
        here.draw_over(numbered);
        for args in [
            json!({}),
            json!({"screen": "overlay"}),
            json!({"window": "overlay"}),
        ] {
            let before = here.captures();
            let reply = s.call("record_screen", &args);
            assert!(reply.ok, "{}", reply.content);
            assert_eq!(here.captures() - before, 4, "{args}");
            assert!(reply.content.contains("window_id 5"), "{}", reply.content);
            assert!(
                reply
                    .content
                    .contains("of this machine, where the overlay is drawn")
            );
            assert_eq!(reply.extra["machine"], LOCAL);
            assert_eq!(reply.extra["overlay_machine"], LOCAL);
            let times: Vec<u64> =
                serde_json::from_value(reply.extra["frames_at_ms"].clone()).unwrap();
            assert_eq!(times.len(), 4);
            for (i, at) in times.iter().enumerate() {
                assert!(*at >= 250 * i as u64, "{times:?}");
            }
        }
        // The game machine was not asked for anything.
        assert_eq!((paired.recordings(), paired.captures()), (0, 0));
        // This machine's windows keep to the run's scope too.
        let other = s.call("record_screen", &json!({"window_id": 9}));
        assert!(other.refused(), "{}", other.content);
        let wrong = s.call("record_screen", &json!({"screen": "both"}));
        assert!(!wrong.ok && wrong.content.contains("\"overlay\" or \"game\""));
    }

    #[test]
    fn game_recordings_stay_on_the_paired_machine_and_prove_no_tracking() {
        // The game alone, in a DMA run: one recording made there, or frame by frame there
        // by an agent that cannot record.
        for can_record in [true, false] {
            let (mut s, paired, here, _dir) = dma_session();
            if !can_record {
                paired.refuse_recordings();
            }
            let reply = s.call("record_screen", &json!({"screen": "game"}));
            assert!(reply.ok, "{}", reply.content);
            assert_eq!(paired.recordings(), u32::from(can_record));
            assert_eq!(paired.captures(), 4);
            assert_eq!(here.captures(), 0);
            assert!(reply.content.contains("window_id 1"), "{}", reply.content);
            assert!(
                reply
                    .content
                    .contains("no evidence of live visual tracking"),
                "{}",
                reply.content
            );
            assert_eq!(reply.extra["machine"], PAIRED);
            assert_eq!(reply.extra["overlay_machine"], LOCAL);
            assert!(reply.extra.get("frames_at_ms").is_none(), "{}", reply.extra);
            assert!(reply.image.is_some());
        }
        // Without an overlay on this machine the paired recording is as it was: one
        // exchange there, with its times.
        let (mut s, paired, _dir) = paired_session(false);
        assert!(!s.overlay_here());
        let reply = s.call("record_screen", &json!({"screen": "game"}));
        assert!(reply.ok, "{}", reply.content);
        assert_eq!(paired.recordings(), 1);
        assert_eq!(reply.extra["machine"], PAIRED);
        assert!(reply.extra.get("overlay_machine").is_none());
        assert_eq!(reply.extra["frames_at_ms"].as_array().unwrap().len(), 4);
        assert!(!reply.content.contains("overlay"));
        // A session on this machine has its overlay here already and takes no second
        // screen.
        let (s, _, _dir) = session(false);
        let s = s.with_overlay_screen(Box::new(FakeDesktop::new(Vec::new())));
        assert!(!s.overlay_here());
    }

    #[test]
    fn a_recording_of_the_wrong_machine_loses_its_frame_times() {
        let frames = json!([0, 250, 500, 750]);
        for (machine, overlay, kept) in [
            (Some(LOCAL), Some(LOCAL), true),
            (Some(PAIRED), Some(LOCAL), false),
            (Some(PAIRED), None, true),
            (Some(LOCAL), None, true),
            (None, None, true),
        ] {
            let mut data = json!({"name": "record_screen", "ok": true, "frames_at_ms": frames});
            if let Some(m) = machine {
                data["machine"] = json!(m);
            }
            if let Some(o) = overlay {
                data["overlay_machine"] = json!(o);
            }
            assert_eq!(drop_off_machine_timing(&mut data), !kept, "{data}");
            assert_eq!(data.get("frames_at_ms").is_some(), kept, "{data}");
        }
    }

    #[test]
    fn a_dma_session_says_where_the_overlay_is_recorded() {
        let (mut s, _, _, _dir) = dma_session();
        let says = "record_screen records the overlay here by default";
        assert!(s.prompt().contains(says), "{}", s.prompt());
        let record = s
            .specs()
            .into_iter()
            .find(|t| t.name == RECORD_TOOL)
            .unwrap();
        assert_eq!(
            record.parameters["properties"]["screen"]["enum"],
            json!(["overlay", "game"])
        );
        // A model without images is not sent to recordings it cannot see.
        s.set_images(false);
        assert!(!s.prompt().contains(says));
        let (plain, _, _dir) = paired_session(false);
        assert!(!plain.prompt().contains(says));
        let record = plain
            .specs()
            .into_iter()
            .find(|t| t.name == RECORD_TOOL)
            .unwrap();
        assert!(record.parameters["properties"].get("screen").is_none());
    }

    #[test]
    fn a_paired_prompt_says_what_to_look_with_after_a_launch() {
        let (mut s, _, _dir) = paired_session(true);
        let after = "with record_screen: the paired machine times the four frames";
        assert!(s.prompt().contains(after), "{}", s.prompt());
        // A model without images is not sent to a picture it cannot see.
        s.set_images(false);
        assert!(!s.prompt().contains("record_screen"));
        assert!(
            s.prompt()
                .contains("read text in its interface with ui_tree")
        );
        let (here, _, _dir) = session(true);
        assert!(!here.prompt().contains(after));
        for control in [true, false] {
            let planner = crate::delegate::paired_planner_prompt(control, None);
            assert!(
                planner.contains("ui_tree for text in the program's interface")
                    && planner.contains("record_screen, with an executor that takes images"),
                "{planner}"
            );
        }
    }

    #[test]
    fn record_screen_keeps_to_approved_windows_and_stops() {
        let (mut s, fake, _dir) = session(false);
        let other = s.call("record_screen", &json!({"window_id": 2}));
        assert!(other.refused(), "{}", other.content);
        assert_eq!(fake.captures(), 0);
        fake.fail_captures_after(2, "the window is gone");
        let lost = s.call("record_screen", &json!({}));
        assert!(!lost.ok && lost.image.is_none(), "{}", lost.content);
        s.stop_signal().request();
        assert!(s.call("record_screen", &json!({})).stopped());
    }

    #[test]
    fn a_contact_sheet_centers_each_frame_in_an_equal_cell() {
        let gray = |w, h, shade: u8| Frame::solid(w, h, [shade, shade, shade, 255]);
        let sheet = contact_sheet(&[
            gray(10, 8, 50),
            gray(4, 8, 100),
            gray(10, 2, 150),
            gray(10, 8, 200),
        ]);
        assert_eq!((sheet.width, sheet.height), (20, 16));
        let at = |x, y| sheet.pixel(x, y).unwrap();
        assert_eq!(at(0, 0), [50, 50, 50, 255]);
        assert_eq!(at(19, 15), [200, 200, 200, 255]);
        // Narrower than its cell: three black pixels on either side.
        assert_eq!((at(12, 0), at(17, 0)), ([0, 0, 0, 255], [0, 0, 0, 255]));
        assert_eq!((at(13, 0)[0], at(16, 7)[0]), (100, 100));
        // Shorter than its cell: three black rows above and below.
        assert_eq!((at(0, 10), at(0, 13)), ([0, 0, 0, 255], [0, 0, 0, 255]));
        assert_eq!((at(0, 11)[0], at(9, 12)[0]), (150, 150));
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
        // The error is what it always was, and the window comes after it.
        assert_eq!(
            error_part(&wait.content),
            "timed out: the screen was still changing after 0.5 seconds. Take a screenshot to see what it shows"
        );
        let image = shown_with_failure(&wait);
        assert_eq!(wait.extra["screen_hash"], json!(image.hash));
        assert!(wait.extra.get("timing").is_none());
        assert!(!wait.refused() && !wait.stopped());
        assert!(
            took >= Duration::from_millis(500) && took < WAIT_FOR_SCREEN,
            "{took:?}"
        );
        // Without a timeout of its own it is the default, well short of the 15 seconds
        // it used to be. The slack is for a busy CI machine.
        let started = Instant::now();
        assert!(!s.call("wait_for_screen", &json!({})).ok);
        let took = started.elapsed();
        assert!(
            took >= WAIT_FOR_SCREEN && took < WAIT_FOR_SCREEN + Duration::from_secs(5),
            "{took:?}"
        );
    }

    /// A ring of small dots with one lit, the next one on every capture.
    fn spinner(captures: u32, frame: &mut Frame) {
        const RING: [(i32, i32); 8] = [
            (0, -12),
            (8, -8),
            (12, 0),
            (8, 8),
            (0, 12),
            (-8, 8),
            (-12, 0),
            (-8, -8),
        ];
        for (i, (x, y)) in RING.into_iter().enumerate() {
            let shade = if i as u32 == captures % 8 { 90 } else { 200 };
            frame.fill(
                Rect::new(200 + x, 150 + y, 4, 4),
                [shade, shade, shade, 255],
            );
        }
    }

    #[test]
    fn a_small_animation_is_waited_out_like_a_large_one() {
        // A button that changes its shade a little is an animation too.
        let blinking: fn(u32, &mut Frame) = |captures, frame| {
            let shade = 200 + 12 * (captures % 2) as u8;
            frame.fill(Rect::new(150, 200, 60, 20), [shade, shade, shade, 255]);
        };
        for draw in [spinner, blinking] {
            let (mut s, fake, _dir) = session(true);
            fake.draw_over(draw);
            let wait = s.call("wait_for_screen", &json!({"timeout_ms": 600}));
            assert!(!wait.ok, "{}", wait.content);
            assert!(wait.content.contains("still changing after 0.6 seconds"));
            shown_with_failure(&wait);
            // An action does not wait for it as long each time, though a look at the
            // window gives the same coarse hash every time.
            let first = s.probe_window(None);
            std::thread::sleep(PROBE_REUSE);
            assert_eq!(s.probe_window(None), first);
            let click = s.call("click", &json!({"x": 50, "y": 60, "look": false}));
            assert!(click.ok, "{}", click.content);
            assert!(click.extra["timing"]["settle_ms"].as_u64() < Some(600));
        }
        // It is still once the spinner is gone, and not before.
        let (mut s, fake, _dir) = session(true);
        fake.draw_over(|captures, frame| {
            if captures < 6 {
                spinner(captures, frame);
            }
        });
        let wait = s.call("wait_for_screen", &json!({}));
        assert!(wait.ok, "{}", wait.content);
        assert_eq!(fake.captures(), 7);
    }

    #[test]
    fn static_text_and_jpeg_noise_are_still_after_two_looks() {
        let noisy: fn(u32, &mut Frame) = |captures, frame| {
            let quality = [75, 85, 70][captures as usize % 3];
            *frame = Frame::from_image_bytes(&frame.to_jpeg(quality).unwrap()).unwrap();
        };
        for draw in [None, Some(noisy)] {
            let (mut s, fake, _dir) = session(true);
            assert!(s.call("type_text", &json!({"text": "all is saved"})).ok);
            if let Some(draw) = draw {
                fake.draw_over(draw);
            }
            let captures = fake.captures();
            let wait = s.call("wait_for_screen", &json!({}));
            assert!(wait.ok, "{}", wait.content);
            assert_eq!(fake.captures() - captures, 2);
        }
    }

    /// How long a call takes that shows no picture, so only waiting counts.
    fn timed(s: &mut DesktopSession, args: Value) -> (DesktopReply, Duration) {
        s.set_images(false);
        let started = Instant::now();
        let reply = s.call("wait_for_screen", &args);
        let took = started.elapsed();
        s.set_images(true);
        (reply, took)
    }

    #[test]
    fn no_capture_starts_that_cannot_end_by_the_deadline() {
        for what in [json!({}), json!({"text": "ready"})] {
            let (mut s, fake, _dir) = session(true);
            fake.set_animating(true);
            fake.slow_captures(Duration::from_millis(400));
            let mut args = what.clone();
            args["timeout_ms"] = json!(1100);
            let (wait, took) = timed(&mut s, args);
            assert!(wait.content.contains("timed out"), "{}", wait.content);
            // At 0 and at 530 ms. A third would run from the deadline to 1500 ms.
            assert_eq!(fake.captures(), 2, "{what}");
            assert!(took < Duration::from_millis(1400), "{what}: {took:?}");
        }
        // One look is too few to say that a window moves.
        let (mut s, fake, _dir) = session(true);
        fake.slow_captures(Duration::from_millis(350));
        let (wait, took) = timed(&mut s, json!({"timeout_ms": 300}));
        assert!(
            wait.content.contains("only once in 0.3"),
            "{}",
            wait.content
        );
        assert_eq!((fake.captures(), s.moving), (1, None));
        assert!(took < Duration::from_millis(650), "{took:?}");
    }

    #[test]
    fn a_wait_on_a_window_slow_to_give_its_elements_keeps_to_its_time() {
        let second = Duration::from_secs(1);
        // A backend that cannot stop reading: one read, and none after it. The picture
        // lists the elements that read gave.
        let (mut s, fake, _dir) = session(true);
        fake.slow_trees(second, false);
        let started = Instant::now();
        let args = json!({"text": "ready", "timeout_ms": 300});
        let wait = s.call("wait_for_screen", &args);
        let took = started.elapsed();
        shown_with_failure(&wait);
        assert!(wait.content.contains("[e3] button"), "{}", wait.content);
        assert!(
            wait.content.contains("there was no time left to read it"),
            "{}",
            wait.content
        );
        assert_eq!((fake.tree_reads(), fake.text_reads().len()), (1, 0));
        assert!(took < Duration::from_millis(1700), "{took:?}");
        // With time left after it the text is still looked for, not the tree again.
        let args = json!({"text": "ready", "timeout_ms": 2400});
        let (wait, took) = timed(&mut s, args);
        assert!(!wait.ok);
        assert_eq!(fake.tree_reads(), 2);
        assert!(!fake.text_reads().is_empty());
        assert!(
            took > Duration::from_millis(2000) && took < Duration::from_millis(2900),
            "{took:?}"
        );
        // Moving, so the read is of an older frame: the picture comes without a list.
        fake.draw_over(|captures, frame| {
            let shade = (captures * 7) as u8;
            frame.fill(Rect::new(150, 100, 60, 60), [shade, 0, 0, 255]);
        });
        let wait = s.call("wait_for_screen", &args_of("ready", 1500));
        shown_with_failure(&wait);
        assert!(wait.content.contains("not listed"), "{}", wait.content);
        assert_eq!(fake.tree_reads(), 3);

        // One that can stop leaves time to read the text, which is there from the start.
        let (mut s, fake, _dir) = session_of(vec![game("Ready")], "game");
        fake.slow_trees(second, true);
        let wait = s.call("wait_for_screen", &args_of("ready", 600));
        assert!(wait.ok, "{}", wait.content);
        let (wait, took) = timed(&mut s, args_of("never", 600));
        assert!(!wait.ok);
        assert!(took < Duration::from_millis(900), "{took:?}");
    }

    fn args_of(text: &str, timeout: u64) -> Value {
        json!({"text": text, "timeout_ms": timeout})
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
        assert_eq!(
            wait.image, None,
            "nothing was captured, so nothing is shown"
        );
        assert_eq!(wait.extra, json!({}));
        assert_eq!(error_part(&wait.content), wait.content);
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
        assert!(s.settle(&Which::Front).is_some());
        let took = started.elapsed();
        assert!(took < Duration::from_millis(400), "{took:?}");
        assert!(
            fake.captures() - captures >= 2,
            "frames newer than the action"
        );
        // Once it is still it is waited for as usual again.
        fake.set_animating(false);
        assert!(s.settle(&Which::Front).is_some());
        assert_eq!(s.moving, None);
        fake.set_animating(true);
        let started = Instant::now();
        assert!(s.settle(&Which::Front).is_some());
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

    /// A session on a stand-in paired desktop that has the helper window open and starts
    /// "Game" (window 7, process 1007) the next time a program is launched, with a program
    /// to launch in the working directory.
    fn paired_session(control: bool) -> (DesktopSession, FakeDesktop, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("game.exe"), "MZ").unwrap();
        let fake = FakeDesktop::new(vec![
            FakeWindow::new(1, "MakingRest Helper", Rect::new(100, 100, 400, 300)),
            FakeWindow::new(2, "Mail", Rect::new(600, 100, 400, 300)),
        ])
        .paired();
        fake.launches(FakeWindow::new(7, "Game", Rect::new(700, 500, 400, 300)));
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
    fn open_app_on_a_paired_desktop_launches_there_and_the_window_can_be_used() {
        let (mut s, fake, _dir) = paired_session(true);
        // The program is not running yet: only the approved helper is listed.
        let before = s.call("list_windows", &json!({}));
        assert!(before.ok, "{}", before.content);
        assert!(!before.content.contains("Game"), "{}", before.content);

        let opened = s.call(
            "open_app",
            &json!({"path": "game.exe", "args": ["--windowed"]}),
        );
        assert!(opened.ok, "{}", opened.content);
        assert!(
            opened.content.contains("on the paired machine")
                && opened.content.contains("window_id: 7"),
            "{}",
            opened.content
        );
        assert_eq!(opened.extra["app_pid"], json!(1007));
        assert_eq!(opened.extra["remote"], json!(true));
        // It went through the paired backend, not a local process.
        let launched = fake.launched();
        assert_eq!(launched.len(), 1);
        assert_eq!(launched[0].0.file_name().unwrap(), "game.exe");
        assert_eq!(launched[0].1, vec!["--windowed".to_string()]);
        assert!(s.apps.is_empty());
        // The paired machine was told to let input reach the new window.
        assert_eq!(fake.launch_approvals(), vec![7]);

        // Its window is listed, can be looked at, and takes input.
        let listed = s.call("list_windows", &json!({}));
        assert!(
            listed.content.contains("window_id 7: \"Game\""),
            "{}",
            listed.content
        );
        let shot = s.call("screenshot", &json!({"window_id": 7}));
        assert!(shot.ok, "{}", shot.content);
        assert!(shot.content.contains("(window_id 7)"), "{}", shot.content);
        let tree = s.call("ui_tree", &json!({"window_id": 7}));
        assert!(tree.ok, "{}", tree.content);
        let typed = s.call("type_text", &json!({"text": "hello", "window_id": 7}));
        assert!(typed.ok, "{}", typed.content);
        assert_eq!(fake.text_of(7), "hello");
        let key = s.call("press_key", &json!({"keys": "enter", "window_id": 7}));
        assert!(key.ok, "{}", key.content);
        assert!(keys_pressed(&fake).iter().any(|k| k == "enter"));
        let click = s.call("click", &json!({"x": 20, "y": 40, "window_id": 7}));
        assert!(click.ok, "{}", click.content);

        // Windows that were never approved stay out of reach.
        let mail = s.call("type_text", &json!({"text": "no", "window_id": 2}));
        assert!(!mail.ok && mail.refused(), "{}", mail.content);
        assert_eq!(fake.text_of(2), "");

        // The program is ended on the paired machine when the run ends.
        s.shutdown();
        assert_eq!(fake.ended(), vec![1007]);
        assert!(s.remote_apps.is_empty());
    }

    #[test]
    fn a_stopped_run_launches_nothing_on_a_paired_desktop() {
        let (mut s, fake, _dir) = paired_session(true);
        s.stop_signal().request();
        let r = s.call("open_app", &json!({"path": "game.exe"}));
        assert!(!r.ok, "{}", r.content);
        assert!(fake.launched().is_empty());
        assert!(fake.launch_approvals().is_empty());
    }

    #[test]
    fn open_app_on_this_machine_still_starts_the_program_itself() {
        // A desktop that is this machine says launching is unsupported, so open_app falls
        // back to starting the program here; the fake started nothing.
        let (mut s, fake, dir) = session(false);
        std::fs::write(dir.path().join("game.exe"), "not a program").unwrap();
        let r = s.call("open_app", &json!({"path": "game.exe"}));
        assert!(!r.ok, "{}", r.content);
        assert!(r.content.contains("could not start"), "{}", r.content);
        assert!(fake.launched().is_empty());
        assert!(!s.paired());
    }

    #[test]
    fn a_paired_desktop_tells_the_model_to_start_a_program_that_is_not_running() {
        for control in [true, false] {
            let (s, _, _dir) = paired_session(control);
            assert!(s.paired());
            let prompt = s.prompt();
            assert!(
                prompt.contains("paired desktop on another machine")
                    && prompt.contains("not a blocker")
                    && prompt.contains("open_app")
                    && prompt.contains("list_windows"),
                "{prompt}"
            );
            assert_eq!(prompt.contains("type_text, press_key"), control, "{prompt}");
            let spec = s.specs().into_iter().find(|t| t.name == APP_TOOL).unwrap();
            assert!(
                spec.description.contains("paired machine"),
                "{}",
                spec.description
            );
            assert!(s.handles("open_app") && s.handles("list_windows"));
        }
        // A desktop on this machine says nothing about a paired one.
        let (local, _, _dir) = session(true);
        assert!(!local.prompt().contains("paired desktop"));
        let spec = local
            .specs()
            .into_iter()
            .find(|t| t.name == APP_TOOL)
            .unwrap();
        assert!(!spec.description.contains("paired machine"));
        // And without a screen there are no desktop tools to start anything with.
        assert!(!NO_SCREEN_PROMPT.contains("open_app"));
    }

    fn installed_game() -> InstalledTarget {
        InstalledTarget {
            exe: Some(r"C:\Games\Fixture Game\game.exe".into()),
            dir: Some(r"C:\Games\Fixture Game".into()),
        }
    }

    #[test]
    fn open_app_starts_the_sessions_installed_game_in_place_on_the_paired_machine() {
        let (mut s, fake, _dir) = paired_session(true);
        fake.set_installed_target(installed_game());
        // Spelled with forward slashes and other casing, it is still the configured game.
        let opened = s.call(
            "open_app",
            &json!({"path": "c:/games/fixture game/GAME.exe", "args": ["-windowed"]}),
        );
        assert!(opened.ok, "{}", opened.content);
        assert_eq!(opened.extra["app_pid"], json!(1007));
        assert_eq!(opened.extra["remote"], json!(true));
        let launched = fake.launched();
        assert_eq!(launched.len(), 1);
        // Started where it is installed, not copied from the working directory.
        assert_eq!(
            launched[0].0,
            std::path::PathBuf::from("c:/games/fixture game/GAME.exe")
        );
        assert_eq!(launched[0].1, vec!["-windowed".to_string()]);
        assert!(s.apps.is_empty());
        // Its window is approved on both sides and takes input.
        assert_eq!(fake.launch_approvals(), vec![7]);
        let typed = s.call("type_text", &json!({"text": "go", "window_id": 7}));
        assert!(typed.ok, "{}", typed.content);
        assert_eq!(fake.text_of(7), "go");
        // And it is ended on the paired machine when the run ends.
        s.shutdown();
        assert_eq!(fake.ended(), vec![1007]);
    }

    #[test]
    fn open_app_keeps_other_paths_to_the_working_directory_when_a_game_is_installed() {
        let (mut s, fake, _dir) = paired_session(true);
        fake.set_installed_target(installed_game());
        for path in [
            r"C:\Windows\System32\cmd.exe",
            r"C:\Games\Other\game.exe",
            r"C:\Games\Fixture Game\..\Other\game.exe",
            r"C:\Games\Fixture Game\readme.txt",
            r"C:\Games\Fixture Game Extra\game.exe",
            r"\\server\share\Fixture Game\game.exe",
            r"\\?\C:\Games\Fixture Game\game.exe",
        ] {
            let r = s.call("open_app", &json!({ "path": path }));
            assert!(!r.ok, "{path}: {}", r.content);
        }
        assert!(fake.launched().is_empty(), "{:?}", fake.launched());
        // A program from the working directory is still copied over and started.
        let built = s.call("open_app", &json!({"path": "game.exe"}));
        assert!(built.ok, "{}", built.content);
        assert_eq!(fake.launched().len(), 1);
        assert!(fake.launched()[0].0.starts_with(_dir.path()));
    }

    #[test]
    fn without_an_installed_target_absolute_paths_are_not_started_on_the_paired_machine() {
        let (mut s, fake, _dir) = paired_session(true);
        let r = s.call(
            "open_app",
            &json!({"path": r"C:\Games\Fixture Game\game.exe"}),
        );
        assert!(!r.ok, "{}", r.content);
        assert!(fake.launched().is_empty());
        // And the guard refuses an installed launch outright.
        assert!(matches!(
            s.guard
                .launch_installed(r"C:\Games\Fixture Game\game.exe", &[]),
            Err(ControlError::Refused(_))
        ));
    }

    #[test]
    fn a_paired_desktop_with_an_installed_game_tells_the_model_its_path() {
        let (s, fake, _dir) = paired_session(true);
        fake.set_installed_target(installed_game());
        let prompt = s.prompt();
        assert!(
            prompt.contains(r"C:\Games\Fixture Game\game.exe")
                && prompt.contains("starts it in place")
                && !prompt.contains("A program that is only installed"),
            "{prompt}"
        );
        let spec = s.specs().into_iter().find(|t| t.name == APP_TOOL).unwrap();
        assert!(
            spec.description.contains(r"C:\Games\Fixture Game\game.exe"),
            "{}",
            spec.description
        );
        // Settings name the installed game for the session; blank values name nothing.
        let settings = makingrest_wbcore::WorkbenchSettings {
            remote_target_exe: Some(r"C:\Games\Fixture Game\game.exe".into()),
            remote_game_dir: Some("  ".into()),
            ..Default::default()
        };
        assert_eq!(
            installed_target_of(&settings),
            Some(InstalledTarget {
                exe: Some(r"C:\Games\Fixture Game\game.exe".into()),
                dir: None,
            })
        );
        assert_eq!(
            installed_target_of(&makingrest_wbcore::WorkbenchSettings::default()),
            None
        );
        let planner = crate::delegate::paired_planner_prompt(true, Some(&installed_game()));
        assert!(
            planner.contains(r"C:\Games\Fixture Game\game.exe"),
            "{planner}"
        );
        assert!(
            crate::delegate::paired_planner_prompt(true, None)
                .contains("only installed on the paired machine cannot be started")
        );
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

    fn session_of(
        windows: Vec<FakeWindow>,
        title: &str,
    ) -> (DesktopSession, FakeDesktop, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDesktop::new(windows);
        let scope = Scope {
            approvals: vec![Approval::Title(title.into())],
            allow_control: true,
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

    fn game(text: &str) -> FakeWindow {
        let mut game = FakeWindow::new(1, "Game", Rect::new(100, 100, 800, 600));
        game.text = text.into();
        game.drawn = vec![makingrest_control::TextLine {
            text: text.into(),
            bounds: Rect::new(300, 400, 120, 20),
        }];
        game
    }

    #[test]
    fn schemas_offer_wait_conditions_window_ids_and_zoomed_looks() {
        let (s, _, _dir) = session(true);
        let specs = s.specs();
        let of = |name: &str| specs.iter().find(|s| s.name == name).unwrap();
        let wait = of("wait_for_screen");
        let timeout = &wait.parameters["properties"]["timeout_ms"];
        assert_eq!(timeout["minimum"], 300);
        assert_eq!(timeout["maximum"], 15_000);
        let told = timeout["description"].as_str().unwrap();
        assert!(told.contains("Default 3000, or 10000 with text"), "{told}");
        assert!(!wait.description.contains("15 seconds"));
        for condition in ["text", "element", "region"] {
            assert!(wait.parameters["properties"][condition].is_object());
        }
        assert_eq!(wait.parameters["required"], json!([]));
        // Every tool that acts on or looks at a window takes its exact id, and every one
        // that shows the window afterwards can show a part of it.
        for tool in LOOK_AFTER {
            let fields = &of(tool).parameters["properties"];
            assert!(fields["window_id"].is_object(), "{tool}");
            assert_eq!(fields["look"]["type"], "boolean", "{tool}");
            assert_eq!(fields["zoom"]["type"], "array", "{tool}");
        }
        for tool in [SCREENSHOT_TOOL, RECORD_TOOL, UI_TREE_TOOL, CLOSE_TOOL] {
            assert!(of(tool).parameters["properties"]["window_id"].is_object());
        }
        let look = &of("press_key").parameters["properties"]["look"]["description"];
        assert!(look.as_str().unwrap().contains("only toggles something"));
        assert!(of("desktop_batch").description.contains("single action"));
        // Without control the wait and its conditions are still there.
        let (look, _, _d) = session(false);
        let wait = look.specs().into_iter().find(|s| s.name == WAIT_TOOL);
        assert!(wait.unwrap().parameters["properties"]["text"].is_object());
    }

    #[test]
    fn the_prompt_says_how_to_save_round_trips() {
        let (s, _, _dir) = session(true);
        let told = s.prompt();
        for part in [
            "or of a window you were just shown",
            "Give look: false on an action whose result you do not need",
            "only toggles something",
            "zoom: [left, top, right, bottom]",
            "not as a batch of one",
            "instead of looking again and again",
            "{\"text\": \"Ready\"}",
            "gives each a window_id",
        ] {
            assert!(told.contains(part), "{part}: {told}");
        }
        let (look, _, _dir) = session(false);
        assert!(look.prompt().contains("so wait once instead of"));
    }

    #[test]
    fn waiting_for_a_text_ends_when_it_shows_even_while_the_window_moves() {
        let (mut s, fake, _dir) = session_of(vec![game("Loading")], "game");
        fake.set_animating(true);
        fake.change_later(Duration::from_millis(400), game("Join  Server"));
        let started = Instant::now();
        let wait = s.call("wait_for_screen", &json!({"text": "join server"}));
        assert!(wait.ok, "{}", wait.content);
        assert!(started.elapsed() >= Duration::from_millis(400));
        assert!(
            wait.content.contains("Found the text \"join server\""),
            "{}",
            wait.content
        );
        assert!(wait.image.is_some(), "and the window is shown");
        // The title is not something the window shows, and the wait keeps to its timeout.
        let started = Instant::now();
        let title = s.call(
            "wait_for_screen",
            &json!({"text": "game", "timeout_ms": 300}),
        );
        assert!(!title.ok);
        assert!(
            title
                .content
                .contains("the text \"game\" did not come within 0.3 seconds"),
            "{}",
            title.content
        );
        assert!(started.elapsed() < Duration::from_millis(900));
        // A value in the window's tree is found without reading the screen.
        let (mut s, _, _dir) = session(true);
        assert!(s.call("type_text", &json!({"text": "all saved"})).ok);
        let wait = s.call("wait_for_screen", &json!({"text": "Saved"}));
        assert!(
            wait.content.contains("in edit \"Text\""),
            "{}",
            wait.content
        );
    }

    #[test]
    fn a_still_window_is_not_read_again_while_waiting() {
        let (mut s, fake, _dir) = session(true);
        let wait = s.call(
            "wait_for_screen",
            &json!({"element": "Continue", "timeout_ms": 700}),
        );
        assert!(!wait.ok, "{}", wait.content);
        assert_eq!(
            fake.tree_reads(),
            1,
            "once while waiting, which also does for what is shown at the end"
        );
        assert!(fake.captures() >= 3);
        // An id says nothing about what is still to come.
        let id = s.call("wait_for_screen", &json!({"element": "e7"}));
        assert!(
            !id.ok && id.content.contains("already listed"),
            "{}",
            id.content
        );
        // A window that is not approved is not waited for.
        let started = Instant::now();
        let other = s.call("wait_for_screen", &json!({"text": "x", "window_id": 2}));
        assert!(other.refused(), "{}", other.content);
        assert!(started.elapsed() < Duration::from_millis(200));
        s.stop_signal().request();
        assert!(s.call("wait_for_screen", &json!({"text": "x"})).stopped());
    }

    #[test]
    fn a_batch_waits_for_what_a_step_brings_up_and_then_uses_it() {
        let (mut s, fake, _dir) = session_of(vec![game("Loading")], "game");
        assert!(s.call("screenshot", &json!({})).ok);
        fake.change_later(Duration::from_millis(300), game("Join server"));
        let batch = s.call(
            "desktop_batch",
            &json!({"actions": [
                {"tool": "click", "arguments": {"x": 20, "y": 200}},
                {"tool": "wait_for_screen", "arguments": {"text": "join server"}},
                {"tool": "click", "arguments": {"element": "join server"}},
            ]}),
        );
        assert!(batch.ok, "{}", batch.content);
        assert!(batch.image.is_some());
        assert_eq!(last_click(&fake), (360, 410));

        // An element, in a window that replaces one without any.
        let (mut s, fake, _dir) = session_of(vec![game("Loading")], "game");
        let menu = FakeWindow::new(1, "Game", Rect::new(100, 100, 800, 600));
        let done = menu.close_button().center();
        fake.change_later(Duration::from_millis(300), menu);
        let batch = s.call(
            "desktop_batch",
            &json!({"actions": [
                {"tool": "wait_for_screen", "arguments": {"element": "Done"}},
                {"tool": "click", "arguments": {"element": "Done"}},
            ], "look": false}),
        );
        assert!(batch.ok, "{}", batch.content);
        assert!(
            batch.content.contains("Found button \"Done\""),
            "{}",
            batch.content
        );
        assert_eq!(last_click(&fake), done);

        // What does not come stops the batch before the steps that need it.
        let (mut s, fake, _dir) = session_of(vec![game("Loading")], "game");
        let batch = s.call(
            "desktop_batch",
            &json!({"actions": [
                {"tool": "wait_for_screen", "arguments": {"text": "ready", "timeout_ms": 300}},
                {"tool": "press_key", "arguments": {"keys": "enter"}},
            ]}),
        );
        assert!(!batch.ok);
        assert!(
            batch.content.contains("Stopped at step 1 of 2"),
            "{}",
            batch.content
        );
        assert!(fake.actions().is_empty());
    }

    #[test]
    fn waiting_for_a_region_sees_a_change_in_it_and_not_one_elsewhere() {
        let (mut s, fake, _dir) = session(true);
        let region = json!([10, 34, 200, 100]);
        let early = s.call("wait_for_screen", &json!({"region": region}));
        assert!(!early.ok && early.content.contains("take a screenshot first"));
        assert!(s.call("screenshot", &json!({})).ok);
        // Nothing changes.
        let still = s.call(
            "wait_for_screen",
            &json!({"region": region, "timeout_ms": 300}),
        );
        assert!(!still.ok, "{}", still.content);
        assert!(
            still.content.contains("a change in the region"),
            "{}",
            still.content
        );
        // The change is in the field, not in the title bar.
        let mut changed = fake.window(1).unwrap();
        changed.text = "score 100".into();
        fake.change_later(Duration::from_millis(200), changed);
        let bar = s.call(
            "wait_for_screen",
            &json!({"region": [0, 0, 400, 20], "timeout_ms": 500}),
        );
        assert!(!bar.ok, "{}", bar.content);
        // The model was shown that change with the failure, so it does not count again.
        shown_with_failure(&bar);
        let seen = json!({"region": region, "timeout_ms": 300});
        assert!(!s.call("wait_for_screen", &seen).ok);
        // It counts from what the model last saw, so one that came before the wait does.
        let mut changed = fake.window(1).unwrap();
        changed.text = "score 2000000".into();
        fake.change_later(Duration::ZERO, changed);
        let wait = s.call("wait_for_screen", &json!({"region": region}));
        assert!(wait.ok, "{}", wait.content);
        assert!(
            wait.content
                .contains("The region from (10, 34) to (200, 100) changed"),
            "{}",
            wait.content
        );
        // The window was shown since, so the same change does not count again.
        let again = s.call(
            "wait_for_screen",
            &json!({"region": region, "timeout_ms": 300}),
        );
        assert!(!again.ok, "{}", again.content);
        let outside = s.call("wait_for_screen", &json!({"region": [900, 0, 990, 50]}));
        assert!(outside.content.contains("outside the last screenshot"));
        let wrong = s.call("wait_for_screen", &json!({"region": [1, 2]}));
        assert!(wrong.content.contains("[left, top, right, bottom]"));
    }

    #[test]
    fn an_action_can_show_just_a_part_of_the_window() {
        let (mut s, fake, _dir) = session(true);
        let part = json!([0, 0, 200, 150]);
        // There has to be a screenshot to measure it in, and nothing is done without one.
        let early = s.call("press_key", &json!({"keys": "tab", "zoom": part}));
        assert!(!early.ok && fake.actions().is_empty(), "{}", early.content);
        assert!(s.call("screenshot", &json!({})).ok);
        let typed = s.call("type_text", &json!({"text": "hi", "zoom": part}));
        assert!(typed.ok, "{}", typed.content);
        assert_eq!(typed.extra["shown"], json!(Rect::new(100, 100, 200, 150)));
        assert!(
            typed.content.contains("The window now: Zoomed view of"),
            "{}",
            typed.content
        );
        let image = typed.image.expect("the part");
        let shown = Frame::from_image_bytes(&image.bytes).unwrap();
        assert_eq!((shown.width, shown.height), (200, 150));
        assert_eq!(
            typed.extra["timing"]["captures"], 2,
            "no capture of its own"
        );
        // Clicks still use the full screenshot.
        let click = s.call("click", &json!({"x": 300, "y": 200, "look": part}));
        assert!(click.ok, "{}", click.content);
        assert_eq!(last_click(&fake), (400, 300));
        assert_eq!(click.extra["shown"], json!(Rect::new(100, 100, 200, 150)));
        // A batch shows it at the end, and look: false shows nothing.
        let batch = s.call(
            "desktop_batch",
            &json!({"actions": [
                {"tool": "press_key", "arguments": {"keys": "tab"}},
                {"tool": "press_key", "arguments": {"keys": "tab"}},
            ], "zoom": part}),
        );
        assert_eq!(batch.extra["shown"], json!(Rect::new(100, 100, 200, 150)));
        let quiet = s.call(
            "press_key",
            &json!({"keys": "tab", "zoom": part, "look": false}),
        );
        assert!(quiet.ok && quiet.image.is_none());
        // One that is too small is refused before anything is done.
        let actions = fake.actions().len();
        let tiny = s.call("press_key", &json!({"keys": "tab", "zoom": [0, 0, 9, 9]}));
        assert!(
            !tiny.ok && tiny.content.contains("too small"),
            "{}",
            tiny.content
        );
        assert_eq!(fake.actions().len(), actions);
        // The probes around a zoomed action are of the window it shows.
        let args = json!({"keys": "tab", "zoom": part});
        let before = s.probe_call("press_key", &args);
        assert!(s.call("press_key", &args).ok);
        let captures = fake.captures();
        assert_eq!(s.probe_call("press_key", &args), before);
        assert_eq!(fake.captures(), captures);
    }

    #[test]
    fn a_zoom_that_no_longer_fits_shows_the_whole_window() {
        let (mut s, fake, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        let mut small = fake.window(1).unwrap();
        small.info.bounds = Rect::new(100, 100, 200, 150);
        fake.change_later(Duration::ZERO, small);
        let key = s.call(
            "press_key",
            &json!({"keys": "tab", "zoom": [250, 160, 390, 290]}),
        );
        assert!(key.ok && key.image.is_some(), "{}", key.content);
        assert!(
            key.content.contains("not there any more"),
            "{}",
            key.content
        );
        assert_eq!(key.extra["shown"], json!(Rect::new(100, 100, 200, 150)));
    }

    #[test]
    fn windows_with_the_same_title_are_told_apart_by_id() {
        let (mut s, fake, _dir) = session_of(
            vec![
                FakeWindow::new(1, "Notes", Rect::new(100, 100, 400, 300)),
                FakeWindow::new(2, "Notes", Rect::new(600, 100, 420, 320)),
                FakeWindow::new(3, "Bank", Rect::new(1100, 100, 300, 300)),
            ],
            "notes",
        );
        let list = s.call("list_windows", &json!({}));
        assert!(
            list.content.contains("- window_id 1: \"Notes\"")
                && list.content.contains("- window_id 2: \"Notes\"")
                && !list.content.contains("Bank"),
            "{}",
            list.content
        );
        // The title alone is an error everywhere, and nothing is done.
        for (tool, args) in [
            ("screenshot", json!({})),
            ("ui_tree", json!({})),
            ("focus_window", json!({})),
            ("close_window", json!({})),
            ("wait_for_screen", json!({})),
            ("wait_for_screen", json!({"text": "x"})),
            ("press_key", json!({"keys": "tab"})),
            ("type_text", json!({"text": "x"})),
            (
                "desktop_batch",
                json!({"actions": [{"tool": "press_key", "arguments": {"keys": "tab"}}]}),
            ),
        ] {
            let mut args = args;
            args["window"] = json!("notes");
            let reply = s.call(tool, &args);
            assert!(
                !reply.ok && reply.content.contains("fits 2 approved windows"),
                "{tool}: {}",
                reply.content
            );
        }
        assert!(fake.actions().is_empty() && fake.closed().is_empty());
        // The id is exact, for looking and for acting, though window 1 is in front.
        let shot = s.call("screenshot", &json!({"window_id": 2}));
        assert_eq!(shot.extra["area"], json!(Rect::new(600, 100, 420, 320)));
        assert!(shot.content.contains("(window_id 2)"), "{}", shot.content);
        let tree = s.call("ui_tree", &json!({"window_id": "2"}));
        assert!(tree.ok, "{}", tree.content);
        let typed = s.call("type_text", &json!({"text": "two", "window_id": 2}));
        assert!(typed.ok, "{}", typed.content);
        assert_eq!(typed.extra["area"], json!(Rect::new(600, 100, 420, 320)));
        assert_eq!(
            (fake.text_of(1), fake.text_of(2)),
            (String::new(), "two".into())
        );
        let wait = s.call(
            "wait_for_screen",
            &json!({"text": "two", "window_id": 1, "timeout_ms": 300}),
        );
        assert!(!wait.ok, "the text is in window 2: {}", wait.content);
        assert!(
            s.call("wait_for_screen", &json!({"text": "two", "window_id": 2}))
                .ok
        );
        // A point or an element of one window is not used on the other.
        for args in [json!({"x": 20, "y": 60}), json!({"element": "e2"})] {
            let mut args = args;
            args["window_id"] = json!(1);
            let wrong = s.call("click", &args);
            assert!(
                !wrong.ok && wrong.content.contains("not window 1"),
                "{}",
                wrong.content
            );
            args["window_id"] = json!(2);
            assert!(s.call("click", &args).ok);
        }
        assert!(s.call("focus_window", &json!({"window_id": 1})).ok);
        assert_eq!(s.pick(&Which::Front).unwrap().id, 1);
        // An unapproved window is refused by id too, without saying what it is.
        let bank = s.call("screenshot", &json!({"window_id": 3}));
        assert!(
            bank.refused() && !bank.content.contains("Bank"),
            "{}",
            bank.content
        );
        let gone = s.call("screenshot", &json!({"window_id": 77}));
        assert!(
            !gone.ok && gone.content.contains("list_windows"),
            "{}",
            gone.content
        );
        let wrong = s.call("press_key", &json!({"keys": "tab", "window_id": "notes"}));
        assert!(
            wrong.content.contains("has to be a number"),
            "{}",
            wrong.content
        );
        assert!(
            s.call("close_window", &json!({"window_id": 2, "look": false}))
                .ok
        );
        assert_eq!(fake.closed(), vec![(2, "two".to_string())]);
    }

    #[test]
    fn a_batch_gives_its_window_to_steps_that_name_none() {
        let windows = || {
            vec![
                FakeWindow::new(1, "Notes one", Rect::new(100, 100, 400, 300)),
                FakeWindow::new(2, "Notes two", Rect::new(600, 100, 400, 300)),
            ]
        };
        for window in [json!({"window": "two"}), json!({"window_id": 2})] {
            let (mut s, fake, _dir) = session_of(windows(), "notes");
            let mut args = window.clone();
            args["actions"] = json!([
                {"tool": "type_text", "arguments": {"text": "b"}},
                {"tool": "type_text", "arguments": {"text": "a", "window_id": 1}},
                {"tool": "type_text", "arguments": {"text": "c"}},
            ]);
            let batch = s.call("desktop_batch", &args);
            assert!(batch.ok, "{}", batch.content);
            assert_eq!(
                (fake.text_of(1), fake.text_of(2)),
                ("a".into(), "bc".into())
            );
            assert_eq!(batch.extra["area"], json!(Rect::new(600, 100, 400, 300)));
        }
        // Keys go to a dialog the window opened while it is in front.
        let (mut s, fake, _dir) = session_of(windows(), "notes");
        let mut dialog = FakeWindow::new(5, "Save as", Rect::new(650, 150, 200, 150));
        dialog.info.owner = Some(2);
        fake.change_later(Duration::ZERO, dialog);
        let batch = s.call(
            "desktop_batch",
            &json!({"window_id": 2, "look": false, "actions": [
                {"tool": "wait_for_screen", "arguments": {"element": "Done"}},
                {"tool": "type_text", "arguments": {"text": "file.txt"}},
            ]}),
        );
        assert!(batch.ok, "{}", batch.content);
        assert_eq!(
            (fake.text_of(5), fake.text_of(2)),
            ("file.txt".into(), String::new())
        );
    }

    fn text_line(text: &str, x: i32, y: i32) -> TextLine {
        TextLine {
            text: text.into(),
            bounds: Rect::new(x, y, 120, 20),
        }
    }

    /// A game on a monitor left of and above the primary one, with a title, a score, and
    /// a button.
    fn menu(score: &str) -> FakeWindow {
        let mut game = FakeWindow::new(1, "Game", Rect::new(-900, -150, 800, 600));
        game.drawn = vec![
            text_line("Space Game", -800, -100),
            text_line(score, -800, 200),
            text_line("Quit", -400, 400),
        ];
        game
    }

    fn texts(s: &DesktopSession) -> Vec<(String, Rect)> {
        let read = s.elements.iter().filter(|e| e.role == "text");
        read.map(|e| (e.name.clone(), e.bounds.unwrap())).collect()
    }

    #[test]
    fn localized_finds_and_waits_read_a_part_of_the_window_not_all_of_it() {
        let (mut s, fake, _dir) = on_monitors(
            vec![menu("Score 10")],
            Approval::Title("game".into()),
            "all",
        );
        assert!(s.call("screenshot", &json!({})).ok);
        assert!(fake.text_reads().is_empty());
        // A find in a region reads the region, on the first try, and gives real places.
        let region = json!([480, 530, 640, 590]);
        let found = s.call("ui_tree", &json!({"find": "quit", "region": region}));
        assert!(found.content.contains("text \"Quit\""), "{}", found.content);
        assert_eq!(
            texts(&s),
            vec![("Quit".into(), Rect::new(-400, 400, 120, 20))]
        );
        // So does a wait in one, for a text and for an element.
        for (what, ok) in [("text", "quit"), ("element", "quit")] {
            let mut args = json!({"region": region, "look": false});
            args[what] = json!(ok);
            let wait = s.call("wait_for_screen", &args);
            assert!(wait.ok, "{}", wait.content);
        }
        assert!(
            s.call("click", &json!({"element": "quit", "look": false}))
                .ok
        );
        assert_eq!(last_click(&fake), (-340, 410));
        // What is elsewhere in the window is not in the region.
        let args = json!({"text": "score", "region": region, "timeout_ms": 300});
        let elsewhere = s.call("wait_for_screen", &args);
        assert!(!elsewhere.ok, "{}", elsewhere.content);
        assert!(
            elsewhere
                .content
                .contains("\"score\" in the region did not"),
            "{}",
            elsewhere.content
        );
        let reads = fake.text_reads();
        assert_eq!(reads.len(), 4);
        assert!(
            reads.iter().all(|&(w, h)| w <= 210 && h <= 110),
            "only the region and room around it: {reads:?}"
        );
    }

    #[test]
    fn a_wait_reads_again_only_the_rows_that_changed_and_gets_the_same_text() {
        let (mut s, fake, _dir) = on_monitors(
            vec![menu("Score 10")],
            Approval::Title("game".into()),
            "all",
        );
        fake.change_later(Duration::from_millis(250), menu("Score 25"));
        let wait = s.call(
            "wait_for_screen",
            &json!({"text": "score 25", "look": false}),
        );
        assert!(wait.ok, "{}", wait.content);
        let reads = fake.text_reads();
        assert_eq!(reads[0], (800, 600), "there is nothing to go by at first");
        assert_eq!(reads.len(), 2, "{reads:?}");
        assert!(reads[1].0 == 800 && reads[1].1 <= 100, "{reads:?}");
        // The lines are those a read of the whole window gives, in the same places.
        let pieced = texts(&s);
        assert_eq!(pieced.len(), 3);
        let all = s.call("ui_tree", &json!({}));
        assert!(all.ok, "{}", all.content);
        assert_eq!(fake.text_reads().last(), Some(&(800, 600)));
        assert_eq!(texts(&s), pieced);
        // What only a line kept from before says is read again before it is believed.
        let mut wrong = menu("Score 25");
        wrong.text = "x".into();
        fake.change_later(Duration::ZERO, wrong);
        let text = s.text.as_mut().unwrap();
        text.lines.push(text_line("Game over", -800, 100));
        let args = json!({"text": "game over", "timeout_ms": 300, "look": false});
        let stale = s.call("wait_for_screen", &args);
        assert!(!stale.ok, "{}", stale.content);
        assert_eq!(fake.text_reads().last(), Some(&(800, 600)));
        // A find in a window that has not changed reads nothing.
        let reads = fake.text_reads().len();
        let found = s.call("ui_tree", &json!({"find": "score"}));
        assert!(found.content.contains("Score 25"), "{}", found.content);
        assert_eq!(fake.text_reads().len(), reads);
        assert_eq!(texts(&s), pieced);
    }

    #[test]
    fn pieced_together_text_drops_what_changed_and_keeps_cut_lines_whole() {
        let line = |text: &str, y: i32| TextLine {
            text: text.into(),
            bounds: Rect::new(-90, y, 60, 20),
        };
        let kept = || ScreenText {
            window: 1,
            area: Rect::new(-100, -200, 400, 480),
            rows: vec![0; 30],
            lines: vec![line("one", -190), line("two", -100), line("six", 200)],
            pieced: None,
        };
        // Row 7 runs from -88 to -72 and takes "two" with it, all of it.
        let mut now = vec![0; 30];
        now[7] = 1;
        let mut text = kept();
        let parts = text.stale_parts(&now).unwrap();
        assert_eq!(parts, vec![(-100 - TEXT_MARGIN, -72 + TEXT_MARGIN)]);
        // "one" cut by the margin is still the "one" that was kept.
        text.add(vec![line("on", -184), line("2", -98)]);
        let names =
            |t: &ScreenText| -> Vec<String> { t.lines.iter().map(|l| l.text.clone()).collect() };
        assert_eq!(names(&text), vec!["one", "2", "six"]);
        // Another text there is not lost, whatever the old line's place was.
        text.add(vec![line("new", 200)]);
        assert!(names(&text).contains(&"new".to_string()));
        // Nothing changed, and nearly everything did.
        assert_eq!(kept().stale_parts(&[0; 30]), Some(Vec::new()));
        assert_eq!(kept().stale_parts(&[1; 30]), None);
        // A changed pixel changes the key of its rows alone.
        let mut frame = Frame::solid(33, 40, [1, 2, 3, 255]);
        let before = row_keys(&frame);
        frame.fill(Rect::new(32, 17, 1, 1), [9, 9, 9, 255]);
        let after = row_keys(&frame);
        assert_eq!(before.len(), 3);
        assert_eq!(
            (before[0], before[2], before[1] == after[1]),
            (after[0], after[2], false)
        );
    }

    #[test]
    fn a_tree_read_right_after_an_action_uses_the_frame_it_settled_on() {
        let (mut s, fake, _dir) = on_monitors(
            vec![menu("Score 10")],
            Approval::Title("game".into()),
            "all",
        );
        assert!(s.call("ui_tree", &json!({})).ok);
        assert!(
            s.call("press_key", &json!({"keys": "tab", "look": false}))
                .ok
        );
        // As good as new, however slow the machine running this is.
        s.left.as_mut().expect("kept for a tree read").1 = Instant::now();
        let captures = fake.captures();
        let tree = s.call("ui_tree", &json!({}));
        assert!(tree.content.contains("Score 10"), "{}", tree.content);
        assert_eq!(fake.captures(), captures);
        // Once only, and not when it is old or the window has moved.
        assert!(s.call("ui_tree", &json!({})).ok);
        assert_eq!(fake.captures(), captures + 1);
        for moved in [false, true] {
            assert!(
                s.call("press_key", &json!({"keys": "tab", "look": false}))
                    .ok
            );
            let left = s.left.as_mut().unwrap();
            left.1 = Instant::now();
            if moved {
                fake.move_window(1, Rect::new(-880, -150, 800, 600));
            } else {
                left.1 -= PROBE_REUSE;
            }
            let captures = fake.captures();
            assert!(s.call("ui_tree", &json!({})).ok);
            assert_eq!(fake.captures(), captures + 1, "moved: {moved}");
        }
    }

    #[test]
    fn a_zoom_is_read_to_a_model_that_takes_no_images() {
        let (mut s, fake, _dir) = on_monitors(
            vec![menu("Score 10")],
            Approval::Title("game".into()),
            "all",
        );
        s.set_images(false);
        assert!(s.call("screenshot", &json!({})).ok);
        let zoom = s.call(
            "screenshot",
            &json!({"x": 60, "y": 320, "width": 200, "height": 100}),
        );
        assert!(zoom.ok && zoom.image.is_none(), "{}", zoom.content);
        assert!(
            zoom.content.contains("\"Score 10\" at (160, 360)"),
            "{}",
            zoom.content
        );
        assert!(!zoom.content.contains("Quit"), "{}", zoom.content);
        let reads = fake.text_reads();
        assert!(reads.len() == 1 && reads[0].0 < 300, "{reads:?}");
        // One that is shown is not read.
        s.set_images(true);
        let zoom = s.call(
            "screenshot",
            &json!({"x": 60, "y": 320, "width": 200, "height": 100}),
        );
        assert!(zoom.image.is_some());
        assert_eq!(fake.text_reads().len(), 1);
    }

    /// The picture that came with a failure, after checking that the reply says so.
    fn shown_with_failure(reply: &DesktopReply) -> &ScreenImage {
        assert!(!reply.ok, "{}", reply.content);
        assert!(reply.content.contains(LAST_CAPTURED), "{}", reply.content);
        let image = reply.image.as_ref().expect("the last captured frame");
        assert_eq!(
            reply.extra["screenshot"],
            json!(image.path.display().to_string())
        );
        assert_eq!(std::fs::read(&image.path).unwrap(), image.bytes);
        image
    }

    #[test]
    fn a_wait_that_times_out_shows_the_last_frame_it_captured() {
        let region = json!([10, 34, 200, 100]);
        for (what, error) in [
            (
                json!({"text": "ready"}),
                "the text \"ready\" did not come within 0.3 seconds",
            ),
            (
                json!({"element": "continue"}),
                "did not come within 0.3 seconds",
            ),
            (
                json!({"region": region}),
                "a change in the region did not come within 0.3 seconds",
            ),
            (
                json!({"text": "ready", "region": region}),
                "in the region did not come within 0.3 seconds",
            ),
        ] {
            let (mut s, fake, _dir) = session(true);
            let before = s.call("screenshot", &json!({})).image.unwrap();
            let mut args = what.clone();
            args["timeout_ms"] = json!(300);
            let wait = s.call("wait_for_screen", &args);
            assert_eq!(shown_with_failure(&wait).bytes, before.bytes, "{what}");
            let said = error_part(&wait.content);
            assert!(said.starts_with("timed out: "), "{said}");
            assert!(said.contains(error), "{said}");
            assert!(said.ends_with("Take a screenshot to see what the window shows"));
            // What is shown lists elements that can be used at once.
            assert!(wait.content.contains("[e"), "{}", wait.content);
            let captures = fake.captures();
            // Only the part asked for, cut from a frame the wait took.
            args["zoom"] = json!([0, 0, 200, 150]);
            let zoomed = s.call("wait_for_screen", &args);
            let part = Frame::from_image_bytes(&shown_with_failure(&zoomed).bytes).unwrap();
            assert_eq!((part.width, part.height), (200, 150), "{what}");
            assert_eq!(zoomed.extra["shown"], json!(Rect::new(100, 100, 200, 150)));
            assert_eq!(error_part(&zoomed.content), said);
            assert!(fake.captures() > captures);
            // What went wrong is shown even to a call that did not want to look.
            args.as_object_mut().unwrap().remove("zoom");
            args["look"] = json!(false);
            shown_with_failure(&s.call("wait_for_screen", &args));
            // A model that takes no images gets the error alone.
            s.set_images(false);
            let blind = s.call("wait_for_screen", &args);
            assert!(blind.image.is_none() && !blind.ok);
            assert_eq!(blind.content, said);
            assert_eq!(blind.extra, json!({}));
        }
    }

    #[test]
    fn a_capture_that_fails_during_a_wait_keeps_its_error_and_the_frame_before_it() {
        for args in [
            json!({}),
            json!({"text": "ready"}),
            json!({"element": "continue"}),
            json!({"region": [10, 34, 200, 100]}),
        ] {
            let (mut s, fake, _dir) = session(true);
            let before = s.call("screenshot", &json!({})).image.unwrap();
            // Anything that moves would end a wait for a region.
            let moves = args.get("region").is_none();
            fake.set_animating(moves);
            fake.fail_captures_after(1, "the screen could not be read");
            let wait = s.call("wait_for_screen", &args);
            let said = error_part(&wait.content);
            assert!(said.contains("the screen could not be read"), "{said}");
            assert!(!said.contains("timed out"), "{said}");
            let image = shown_with_failure(&wait);
            assert_eq!(image.bytes != before.bytes, moves, "{args}");
        }
        // Also when time runs out on the first look that fails. That look takes as long as
        // the whole wait may, so it is the last one on a busy machine too.
        let (mut s, fake, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        let limit = Duration::from_secs(2);
        fake.fail_captures_slowly_after(1, "the screen could not be read", limit);
        let captures = fake.captures();
        let wait = s.call(
            "wait_for_screen",
            &json!({"element": "continue", "timeout_ms": limit.as_millis() as u64}),
        );
        let said = error_part(&wait.content);
        assert!(said.contains("the screen could not be read"), "{said}");
        assert_eq!(
            fake.captures() - captures,
            2,
            "one look, then one that fails"
        );
        shown_with_failure(&wait);
        // Nothing is shown once the run is stopped.
        let (mut s, _, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        s.stop_signal().request();
        let stopped = s.call("wait_for_screen", &json!({"text": "ready"}));
        assert!(stopped.stopped() && stopped.image.is_none());
        assert_eq!(stopped.extra, json!({"stopped": true}));
    }

    #[test]
    fn a_batch_that_stops_shows_the_window_and_keeps_its_error_fields() {
        let (mut s, fake, _dir) = session(true);
        assert!(s.call("screenshot", &json!({})).ok);
        // A wait that times out: its last frame is shown, without another capture.
        let steps = json!([
            {"tool": "type_text", "arguments": {"text": "hello"}},
            {"tool": "wait_for_screen", "arguments": {"text": "ready", "timeout_ms": 300}},
            {"tool": "press_key", "arguments": {"keys": "enter"}},
        ]);
        let batch = s.call("desktop_batch", &json!({"actions": steps}));
        let image = shown_with_failure(&batch).clone();
        let said = error_part(&batch.content);
        assert!(said.starts_with("Stopped at step 2 of 3."), "{said}");
        assert!(said.contains("wait_for_screen FAILED: timed out"), "{said}");
        assert!(said.ends_with("Fix the cause and carry on from there."));
        assert!(!batch.refused());
        let now = s.call("screenshot", &json!({})).image.unwrap();
        assert_eq!(image.bytes, now.bytes, "with what the first step typed");
        // A refused step keeps saying so, with the part that was asked for.
        let refused = s.call(
            "desktop_batch",
            &json!({"actions": [
                {"tool": "press_key", "arguments": {"keys": "tab"}},
                {"tool": "press_key", "arguments": {"keys": "win+r"}},
            ], "zoom": [0, 0, 200, 150], "look": true}),
        );
        shown_with_failure(&refused);
        assert!(refused.refused() && refused.extra["reason"].is_string());
        assert_eq!(refused.extra["shown"], json!(Rect::new(100, 100, 200, 150)));
        // A step the batch cannot run, after one it did.
        let wrong = s.call(
            "desktop_batch",
            &json!({"actions": [
                {"tool": "press_key", "arguments": {"keys": "tab"}},
                {"tool": "screenshot", "arguments": {}},
            ]}),
        );
        shown_with_failure(&wrong);
        assert!(error_part(&wrong.content).contains("cannot run"));
        // One that did nothing has nothing new to show.
        let empty = s.call("desktop_batch", &json!({"actions": []}));
        assert!(!empty.ok && empty.image.is_none());
        // The window cannot be captured: the step's own error stays, and no old picture
        // passes for what the steps did.
        fake.fail_captures(Some("the screen could not be read"));
        let blind = s.call("desktop_batch", &json!({"actions": steps}));
        assert!(!blind.ok && blind.image.is_none());
        assert!(
            blind.content.contains("the screen could not be read"),
            "{}",
            blind.content
        );
        assert_eq!(blind.extra, json!({}));
    }
}
