//! The guard: every capture and action goes through it, and anything outside the windows
//! a person approved is refused with a reason.
//!
//! The rules:
//!
//! * Control (mouse and keyboard) is off unless the scope allows it.
//! * A window is in scope when its title contains an approved title (ignoring case), when
//!   it was approved by id or by process, or when an approved window owns it, which
//!   covers its dialogs. Approving the full desktop puts everything in scope.
//! * A pointer action is allowed only when the window under every point it touches is in
//!   scope and the point is inside that window's frame. The pointer is moved there first
//!   and the window under the real pointer position is checked again, so a window that
//!   pops up between the check and the press cannot receive the click.
//! * Keys and text go only to an approved window. The guard brings it to the front first,
//!   checks that it really is in front, and checks again between chunks of text, so typing
//!   stops if the person clicks into another window halfway.
//! * Key combinations that switch windows or open system UI are refused, and so is the
//!   stop hotkey, so the agent cannot press it for the person.
//! * Captures are limited to approved windows, unless the full desktop is approved. A
//!   capture made from screen pixels has any window that is not approved and sits in
//!   front of the captured area painted over, so a covering window's contents never
//!   reach the model.
//! * Once the stop signal fires, everything is refused.

use crate::{
    Action, Capture, CaptureTarget, ControlError, Desktop, STOP_HOTKEY, StopSignal, TimedCapture,
    TreeLimits, UiNode, WindowInfo, parse_combo,
};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Text is typed in chunks of this many characters, with a focus check before each. The
/// check costs a few system calls, far less than sending the characters, and it is what
/// stops typing when the person clicks into another window halfway through.
const TYPE_CHUNK: usize = 16;
/// How long to wait at most, after raising a covered window, for it to be what is under
/// the pointer. It is checked every `RAISE_POLL_MS`, and is usually there at once.
const RAISE_SETTLE_MS: u64 = 120;
const RAISE_POLL_MS: u64 = 10;
/// How long the window list a UI tree was read with still answers `approved_windows`.
/// Placing a tree's elements in a screenshot asks where the window is once for each.
const LISTED_KEPT: Duration = Duration::from_millis(250);
/// What a window that is not approved looks like in a capture.
const MASK: [u8; 4] = [0, 0, 0, 255];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Approval {
    /// Windows whose title contains this text, ignoring case.
    Title(String),
    Window(u64),
    /// Every window of a process, such as a browser the runtime started itself.
    Process(u32),
    /// Every window of an executable, such as `notepad.exe`. This is steadier than a
    /// title, which changes as the app works, and it is what `--process` uses.
    ProcessName(String),
    FullDesktop,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub approvals: Vec<Approval>,
    /// Mouse and keyboard actions are allowed. Without it only capture and UI reading work.
    pub allow_control: bool,
    /// Which monitor the run uses. `primary` unless changed. Input outside it is refused
    /// and captures show only it.
    #[serde(default)]
    pub monitor: crate::MonitorChoice,
}

impl Scope {
    pub fn is_empty(&self) -> bool {
        self.approvals.is_empty()
    }

    pub fn full_desktop(&self) -> bool {
        self.approvals.contains(&Approval::FullDesktop)
    }

    fn approves_directly(&self, w: &WindowInfo) -> bool {
        let title = w.title.to_lowercase();
        self.approvals.iter().any(|a| match a {
            Approval::Title(t) => !t.trim().is_empty() && title.contains(&t.to_lowercase()),
            Approval::Window(id) => *id == w.id,
            Approval::Process(pid) => *pid == w.process_id,
            Approval::ProcessName(name) => {
                !name.trim().is_empty()
                    && w.process_name.eq_ignore_ascii_case(name.trim())
                    // A window whose process could not be read must not match by accident.
                    && !w.process_name.is_empty()
            }
            Approval::FullDesktop => true,
        })
    }

    /// Whether a window is in scope, given every window on the desktop (to follow owners).
    pub fn approves(&self, w: &WindowInfo, all: &[WindowInfo]) -> bool {
        if self.approves_directly(w) {
            return true;
        }
        let mut owner = w.owner;
        for _ in 0..8 {
            let Some(id) = owner else { break };
            match all.iter().find(|o| o.id == id) {
                Some(o) if self.approves_directly(o) => return true,
                Some(o) => owner = o.owner,
                None => break,
            }
        }
        false
    }

    /// A short description for logs and prompts.
    pub fn describe(&self) -> String {
        if self.approvals.is_empty() {
            return "nothing".into();
        }
        let parts: Vec<String> = self
            .approvals
            .iter()
            .map(|a| match a {
                Approval::Title(t) => format!("windows titled \"{t}\""),
                Approval::Window(id) => format!("window {id}"),
                Approval::Process(pid) => format!("windows of process {pid}"),
                Approval::ProcessName(name) => format!("windows of {name}"),
                Approval::FullDesktop => "the full desktop".into(),
            })
            .collect();
        parts.join(", ")
    }
}

/// A desktop backend wrapped in the scope rules.
pub struct Guard {
    desktop: Box<dyn Desktop>,
    scope: Scope,
    stop: StopSignal,
    listed: Option<Listed>,
}

/// The window list the last UI tree was read with, kept while its elements are placed.
struct Listed {
    /// The window the tree is of.
    window: u64,
    all: Vec<WindowInfo>,
    at: Instant,
}

impl Guard {
    pub fn new(desktop: Box<dyn Desktop>, scope: Scope, stop: StopSignal) -> Self {
        Self {
            desktop,
            scope,
            stop,
            listed: None,
        }
    }

    pub fn backend(&self) -> &str {
        self.desktop.backend()
    }

    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    pub fn stop_signal(&self) -> &StopSignal {
        &self.stop
    }

    /// Adds an approval, such as the process of a browser the runtime just started.
    pub fn approve(&mut self, approval: Approval) {
        self.listed = None;
        if !self.scope.approvals.contains(&approval) {
            self.scope.approvals.push(approval);
        }
    }

    fn check_stop(&self) -> Result<(), ControlError> {
        if self.stop.is_stopped() {
            Err(ControlError::Stopped)
        } else {
            Ok(())
        }
    }

    /// Windows in scope, front to back.
    ///
    /// Right after `ui_tree` this is the list the tree was read with, as long as the
    /// tree's window has not moved, so that placing hundreds of elements does not list
    /// every window for each. Checks on captures and actions never use that list.
    pub fn approved_windows(&mut self) -> Result<Vec<WindowInfo>, ControlError> {
        if let Some(listed) = self.listed.take()
            && self.still_there(&listed)
        {
            let approved = self.in_scope(&listed.all);
            self.listed = Some(listed);
            return Ok(approved);
        }
        self.approved_now()
    }

    /// Whether a kept window list is recent and its window is still where it was.
    fn still_there(&mut self, listed: &Listed) -> bool {
        if listed.at.elapsed() >= LISTED_KEPT {
            return false;
        }
        match self.desktop.window_bounds(listed.window) {
            Ok(now) => listed
                .all
                .iter()
                .any(|w| w.id == listed.window && Some(w.bounds) == now),
            // A backend that cannot say is trusted for the short time the list is kept.
            Err(ControlError::Unsupported(_)) => true,
            Err(_) => false,
        }
    }

    /// `approved_windows`, always listed anew.
    fn approved_now(&mut self) -> Result<Vec<WindowInfo>, ControlError> {
        let all = self.desktop.windows()?;
        Ok(self.in_scope(&all))
    }

    fn in_scope(&self, all: &[WindowInfo]) -> Vec<WindowInfo> {
        all.iter()
            .filter(|w| self.scope.approves(w, all))
            .cloned()
            .collect()
    }

    /// Every window on the desktop, for `makingrest windows`. Not offered to the model.
    pub fn all_windows(&mut self) -> Result<Vec<WindowInfo>, ControlError> {
        self.desktop.windows()
    }

    pub fn monitors(&mut self) -> Result<Vec<crate::Monitor>, ControlError> {
        self.desktop.monitors()
    }

    /// An approved window by its exact id, which stays the same while the window exists,
    /// whatever its title becomes.
    pub fn window_by_id(&mut self, id: u64) -> Result<WindowInfo, ControlError> {
        let all = self.desktop.windows()?;
        match all.iter().find(|w| w.id == id) {
            Some(w) if self.scope.approves(w, &all) => Ok(w.clone()),
            // Its title is left out: ids are easy to guess, and the window is not the
            // model's to know about.
            Some(_) => Err(ControlError::Refused(format!(
                "window {id} is not one of the approved windows ({})",
                self.scope.describe()
            ))),
            None => Err(ControlError::NotFound(format!(
                "no open window has the id {id}. It may have closed; list_windows shows the ids there are now"
            ))),
        }
    }

    /// Whether `window` is `owner` or belongs to it, the way a dialog or a menu belongs
    /// to the window that opened it.
    pub fn belongs_to(&mut self, window: u64, owner: u64) -> Result<bool, ControlError> {
        Ok(window == owner || owned_by(&self.desktop.windows()?, window, owner))
    }

    /// The approved window with keyboard focus when it belongs to `window`, such as a
    /// dialog it opened. Keys meant for `window` go there.
    pub fn front_dialog(&mut self, window: u64) -> Result<Option<u64>, ControlError> {
        let all = self.desktop.windows()?;
        Ok(all
            .iter()
            .find(|w| w.foreground)
            .filter(|w| w.id != window && owned_by(&all, w.id, window))
            .filter(|w| self.scope.approves(w, &all))
            .map(|w| w.id))
    }

    /// An approved window: the one whose title contains `title` when given, or else the
    /// front most approved window. When several fit, one that reaches onto the chosen
    /// monitor comes before one that is wholly on another, which could not be captured.
    ///
    /// A title has to mean one window. The whole title of one window means that window,
    /// even when others contain it, and anything else that fits several is an error that
    /// lists them with their ids, since guessing could act on the wrong one.
    pub fn pick_window(&mut self, title: Option<&str>) -> Result<WindowInfo, ControlError> {
        let approved = self.approved_now()?;
        let mut fitting: Vec<WindowInfo> = match title.map(str::trim).filter(|t| !t.is_empty()) {
            Some(t) => {
                let needle = t.to_lowercase();
                approved
                    .into_iter()
                    .filter(|w| w.title.to_lowercase().contains(&needle))
                    .collect()
            }
            // A click-through overlay does not make a useful default target: pick the
            // window that actually receives input unless one is named.
            None => approved
                .into_iter()
                .filter(|w| !self.desktop.window_passes_input(w.id).unwrap_or(false))
                .collect(),
        };
        let mut at = 0;
        if fitting.len() > 1 {
            let area = self.monitor_area()?;
            let reachable = |i: &usize| {
                area.is_none_or(|area| {
                    !fitting[*i].minimized && fitting[*i].bounds.intersect(&area).is_some()
                })
            };
            match title.map(str::trim).filter(|t| !t.is_empty()) {
                None => at = (0..fitting.len()).find(reachable).unwrap_or(0),
                Some(t) => {
                    let whole =
                        |i: &usize| fitting[*i].title.trim().to_lowercase() == t.to_lowercase();
                    let mut meant: Vec<usize> = (0..fitting.len()).filter(whole).collect();
                    if meant.is_empty() {
                        meant = (0..fitting.len()).collect();
                    }
                    if meant.len() > 1 {
                        meant.retain(reachable);
                    }
                    match meant[..] {
                        [only] => at = only,
                        _ => return Err(ambiguous(t, &fitting)),
                    }
                }
            }
        }
        let found = (!fitting.is_empty()).then(|| fitting.swap_remove(at));
        found.ok_or_else(|| match title {
            Some(t) if !t.trim().is_empty() => ControlError::NotFound(format!(
                "no approved window has \"{t}\" in its title. Approved: {}",
                self.scope.describe()
            )),
            _ => ControlError::NotFound(format!(
                "no approved window is open. Approved: {}",
                self.scope.describe()
            )),
        })
    }

    /// Checks that a window is approved, and hands back the window list that says so.
    fn approved_window(&mut self, id: u64) -> Result<Vec<WindowInfo>, ControlError> {
        let all = self.desktop.windows()?;
        self.check_listed(id, &all)?;
        Ok(all)
    }

    /// Checks that a window is approved, going by this window list.
    fn check_listed(&self, id: u64, all: &[WindowInfo]) -> Result<(), ControlError> {
        match all.iter().find(|w| w.id == id) {
            Some(w) if self.scope.approves(w, all) => Ok(()),
            Some(w) => Err(ControlError::Refused(format!(
                "window \"{}\" is not one of the approved windows ({})",
                w.title,
                self.scope.describe()
            ))),
            None => Err(ControlError::NotFound(format!("window {id} is gone"))),
        }
    }

    pub fn capture(&mut self, target: &CaptureTarget) -> Result<Capture, ControlError> {
        self.capture_with(target, false)
    }

    /// `capture`, looking at the screen for real rather than reusing a frame the backend
    /// kept from a moment ago.
    pub fn capture_fresh(&mut self, target: &CaptureTarget) -> Result<Capture, ControlError> {
        self.capture_with(target, true)
    }

    /// Captures `target` anew at each of the `due` times in one exchange with a backend
    /// that can do that, such as a paired desktop. Each frame gets the checks and the
    /// blanking a capture of its own would, going by the windows there were when it was
    /// taken, so a window that stops being approved halfway ends the recording.
    pub fn record(
        &mut self,
        target: &CaptureTarget,
        due: &[Duration],
    ) -> Result<Vec<TimedCapture>, ControlError> {
        self.listed = None;
        self.check_stop()?;
        let (target, chosen) = self.capture_target(target)?;
        let frames = self.desktop.record(&target, due, &self.stop)?;
        self.check_stop()?;
        if frames.len() != due.len() {
            return Err(ControlError::Failed(format!(
                "{} frames were asked for and {} came back",
                due.len(),
                frames.len()
            )));
        }
        frames
            .into_iter()
            .map(|mut taken| {
                self.check_target(&target, &taken.windows)?;
                self.mask_unapproved(&target, &mut taken.capture, &taken.windows);
                taken.capture = clip_capture(taken.capture, chosen)?;
                Ok(taken)
            })
            .collect()
    }

    fn capture_with(
        &mut self,
        target: &CaptureTarget,
        fresh: bool,
    ) -> Result<Capture, ControlError> {
        self.listed = None;
        self.check_stop()?;
        let (target, chosen) = self.capture_target(target)?;
        let mut capture = if fresh {
            self.desktop.capture_fresh(&target)?
        } else {
            self.desktop.capture(&target)?
        };
        if !self.scope.full_desktop() && capture.method != "print_window" {
            let all = self.desktop.windows()?;
            self.mask_unapproved(&target, &mut capture, &all);
        }
        clip_capture(capture, chosen)
    }

    /// Checks that `target` may be captured, going by this window list, which matters
    /// only for a window or a region.
    fn check_target(&self, target: &CaptureTarget, all: &[WindowInfo]) -> Result<(), ControlError> {
        match target {
            CaptureTarget::Window(id) => self.check_listed(*id, all),
            _ if self.scope.full_desktop() => Ok(()),
            CaptureTarget::Region(rect) => {
                let inside = all.iter().any(|w| {
                    w.bounds.intersect(rect) == Some(*rect) && self.scope.approves(w, all)
                });
                if inside {
                    return Ok(());
                }
                Err(ControlError::Refused(format!(
                    "the region {rect} is not inside an approved window"
                )))
            }
            CaptureTarget::Desktop | CaptureTarget::Monitor(_) => Err(ControlError::Refused(
                "capturing a whole monitor needs the full desktop approved. Capture an approved window instead".into(),
            )),
        }
    }

    /// Checks that `target` may be captured, and says what to ask the backend for and
    /// which monitor to keep to.
    fn capture_target(
        &mut self,
        target: &CaptureTarget,
    ) -> Result<(CaptureTarget, Option<crate::Rect>), ControlError> {
        let listed = match target {
            CaptureTarget::Window(_) => true,
            CaptureTarget::Region(_) => !self.scope.full_desktop(),
            _ => false,
        };
        let all = if listed {
            self.desktop.windows()?
        } else {
            Vec::new()
        };
        self.check_target(target, &all)?;
        let chosen = self.monitor_area()?;
        // The chosen monitor is picked before anything is captured, so what is on the
        // others, or a fault in reading them, has no part in it.
        let narrowed = match (target, chosen) {
            (CaptureTarget::Desktop, Some(_)) => {
                let monitors = self.desktop.monitors()?;
                crate::resolve_monitor(&self.scope.monitor, &monitors)
                    .index
                    .map(CaptureTarget::Monitor)
            }
            (CaptureTarget::Region(rect), Some(area)) => {
                let part = rect.intersect(&area).ok_or_else(|| {
                    ControlError::Refused(format!(
                        "the region {rect} is outside the chosen monitor ({area})"
                    ))
                })?;
                Some(CaptureTarget::Region(part))
            }
            _ => None,
        };
        Ok((narrowed.unwrap_or_else(|| target.clone()), chosen))
    }

    /// Paints over windows that are not approved and sit in front of what was captured,
    /// going by the windows there were at that time.
    ///
    /// A window or region capture made from screen pixels shows whatever is on top there.
    /// A window drawn by `PrintWindow` shows only itself, so it needs none of this.
    fn mask_unapproved(&self, target: &CaptureTarget, capture: &mut Capture, all: &[WindowInfo]) {
        if self.scope.full_desktop() || capture.method == "print_window" {
            return;
        }
        // Windows are listed front to back, so the ones before the captured window (or
        // the approved window the region lies in) are the ones that can cover it.
        let behind = match target {
            CaptureTarget::Window(id) => all.iter().position(|w| w.id == *id),
            CaptureTarget::Region(rect) => all.iter().position(|w| {
                !w.minimized
                    && w.bounds.intersect(rect) == Some(*rect)
                    && self.scope.approves(w, all)
            }),
            _ => return,
        };
        let front = &all[..behind.unwrap_or(all.len())];
        let area = capture.area;
        for w in front {
            if w.minimized || self.scope.approves(w, all) {
                continue;
            }
            if let Some(cover) = w.bounds.intersect(&area) {
                let local = crate::Rect::new(
                    cover.x - area.x,
                    cover.y - area.y,
                    cover.width,
                    cover.height,
                );
                capture.frame.fill(local, MASK);
            }
        }
    }

    pub fn ui_tree(&mut self, window: u64, limits: TreeLimits) -> Result<UiNode, ControlError> {
        self.tree_with(window, |desktop| desktop.ui_tree(window, limits))
    }

    /// `ui_tree`, cut short after `time` where the backend can do that.
    pub fn ui_tree_within(
        &mut self,
        window: u64,
        limits: TreeLimits,
        time: Duration,
    ) -> Result<UiNode, ControlError> {
        self.tree_with(window, |desktop| {
            desktop.ui_tree_within(window, limits, time)
        })
    }

    fn tree_with(
        &mut self,
        window: u64,
        read: impl FnOnce(&mut dyn Desktop) -> Result<UiNode, ControlError>,
    ) -> Result<UiNode, ControlError> {
        self.listed = None;
        self.check_stop()?;
        let all = self.approved_window(window)?;
        let tree = read(self.desktop.as_mut())?;
        self.listed = Some(Listed {
            window,
            all,
            at: Instant::now(),
        });
        Ok(tree)
    }

    /// Reads the text an approved window shows, with its place on the desktop. Covering
    /// windows that are not approved are blanked out first, as in a screenshot.
    pub fn read_text(&mut self, window: u64) -> Result<Vec<crate::TextLine>, ControlError> {
        let capture = self.capture(&CaptureTarget::Window(window))?;
        self.text_in(&capture)
    }

    /// `read_text` for the part of the window inside `region`, a rectangle of the
    /// desktop. Only those pixels are read, which takes less time the fewer they are.
    pub fn read_text_in(
        &mut self,
        window: u64,
        region: crate::Rect,
    ) -> Result<Vec<crate::TextLine>, ControlError> {
        let capture = self.capture(&CaptureTarget::Window(window))?;
        self.text_of(&capture, Some(region))
    }

    /// `read_text`, or with `region` `read_text_in`, for a capture this guard has already
    /// handed out, so looking at a window and reading it takes one capture and is about
    /// the same moment. What was blanked out of the capture stays unread.
    pub fn text_of(
        &mut self,
        capture: &Capture,
        region: Option<crate::Rect>,
    ) -> Result<Vec<crate::TextLine>, ControlError> {
        self.check_stop()?;
        match region {
            None => self.text_in(capture),
            Some(region) => self.text_in(&part_of(capture, region)?),
        }
    }

    fn text_in(&mut self, capture: &Capture) -> Result<Vec<crate::TextLine>, ControlError> {
        let area = capture.area;
        let lines = self.desktop.read_text(&capture.frame)?;
        Ok(lines
            .into_iter()
            .map(|mut line| {
                line.bounds.x += area.x;
                line.bounds.y += area.y;
                line
            })
            .collect())
    }

    pub fn focus(&mut self, window: u64) -> Result<(), ControlError> {
        self.listed = None;
        self.check_stop()?;
        if !self.scope.allow_control {
            return Err(ControlError::Refused(
                "desktop control is off for this run. Start it with --allow-control to let the agent use the mouse and keyboard".into(),
            ));
        }
        self.approved_window(window)?;
        self.desktop.focus(window)
    }

    pub fn close_window(&mut self, window: u64) -> Result<(), ControlError> {
        self.listed = None;
        self.check_stop()?;
        if !self.scope.allow_control {
            return Err(ControlError::Refused(
                "desktop control is off for this run, so windows cannot be closed".into(),
            ));
        }
        self.approved_window(window)?;
        self.desktop.close_window(window)
    }

    /// Starts a program on the machine the backend shows and approves its process, so
    /// its windows are in scope. A backend for this machine says it is unsupported, and
    /// the caller starts the program itself.
    pub fn launch_program(
        &mut self,
        program: &std::path::Path,
        args: &[String],
    ) -> Result<u32, ControlError> {
        self.check_stop()?;
        let pid = self.desktop.launch_program(program, args)?;
        self.approve(Approval::Process(pid));
        Ok(pid)
    }

    /// Lets input reach a window of a program `launch_program` started. Only a window of
    /// an approved process qualifies, so this never widens what the run may touch.
    pub fn approve_launched(&mut self, window: u64) -> Result<(), ControlError> {
        self.check_stop()?;
        let w = self.window_by_id(window)?;
        let launched = self
            .scope
            .approvals
            .iter()
            .any(|a| matches!(a, Approval::Process(pid) if *pid == w.process_id));
        if !launched {
            return Err(ControlError::Refused(format!(
                "window {window} does not belong to a program this run started"
            )));
        }
        self.desktop.approve_launched(window)
    }

    /// Ends a program `launch_program` or `launch_installed` started.
    pub fn end_program(&mut self, pid: u32) -> Result<(), ControlError> {
        self.desktop.end_program(pid)
    }

    /// The installed program or game folder the backend's machine lets this run start.
    pub fn installed_target(&self) -> Option<crate::InstalledTarget> {
        self.desktop.installed_target()
    }

    /// Starts a program already installed on the machine the backend shows and approves
    /// its process. Only the declared target program, or a program in the declared game
    /// folder, qualifies; that machine checks the path again against its own files.
    pub fn launch_installed(&mut self, path: &str, args: &[String]) -> Result<u32, ControlError> {
        self.check_stop()?;
        let Some(target) = self.desktop.installed_target() else {
            return Err(ControlError::Refused(
                "no installed program was set for this run on the paired machine".into(),
            ));
        };
        if !target.covers(path) {
            return Err(ControlError::Refused(format!(
                "{path} is neither the run's target program nor inside its game folder"
            )));
        }
        let pid = self.desktop.launch_installed(path, args)?;
        self.approve(Approval::Process(pid));
        Ok(pid)
    }

    /// Checks an action against the scope without doing it: the same checks `perform`
    /// makes, the chosen monitor included.
    pub fn check(&mut self, action: &Action, window: Option<u64>) -> Result<(), ControlError> {
        self.check_with_windows(action, window).map(|_| ())
    }

    /// The chosen monitor's rectangle, or `None` for every monitor.
    pub fn monitor_area(&mut self) -> Result<Option<crate::Rect>, ControlError> {
        if self.scope.monitor == crate::MonitorChoice::All {
            return Ok(None);
        }
        let monitors = self.desktop.monitors()?;
        Ok(crate::resolve_monitor(&self.scope.monitor, &monitors).area)
    }

    fn check_monitor_points(&mut self, action: &Action) -> Result<(), ControlError> {
        if action.points().is_empty() {
            return Ok(());
        }
        let Some(area) = self.monitor_area()? else {
            return Ok(());
        };
        for (x, y) in action.points() {
            if !area.contains(x, y) {
                return Err(ControlError::Refused(format!(
                    "({x}, {y}) is outside the chosen monitor, which covers {area}. Only that monitor is used for this run"
                )));
            }
        }
        Ok(())
    }

    /// Keyboard input goes to the window in front. If that window is wholly on another
    /// monitor, the keys would act outside the chosen monitor, so they are refused.
    fn check_monitor_keyboard(
        &mut self,
        action: &Action,
        window: Option<u64>,
    ) -> Result<(), ControlError> {
        if !action.uses_keyboard() {
            return Ok(());
        }
        let Some(area) = self.monitor_area()? else {
            return Ok(());
        };
        let target = match window {
            Some(id) => Some(id),
            None => self.desktop.foreground()?,
        };
        let Some(target) = target else { return Ok(()) };
        if let Some(w) = self.desktop.windows()?.iter().find(|w| w.id == target)
            && w.bounds.intersect(&area).is_none()
        {
            return Err(ControlError::Refused(format!(
                "\"{}\" has keyboard focus but is on another monitor, outside the chosen monitor ({area})",
                w.title
            )));
        }
        Ok(())
    }

    /// Checks an action against the scope and hands back the window list it used, so the
    /// caller can act on it without enumerating the desktop again.
    fn check_with_windows(
        &mut self,
        action: &Action,
        window: Option<u64>,
    ) -> Result<Vec<WindowInfo>, ControlError> {
        self.check_stop()?;
        self.check_enabled()?;
        self.check_keys(action)?;
        self.check_monitor_points(action)?;
        self.check_monitor_keyboard(action, window)?;
        if self.scope.full_desktop() {
            return Ok(Vec::new());
        }
        let (all, under) = self.snapshot_points(action)?;
        for ((x, y), hit) in action.points().into_iter().zip(under) {
            self.check_point(&all, x, y, hit)?;
        }
        self.check_keyboard_target_in(action, window, &all)?;
        Ok(all)
    }

    /// Control has to be on and the screen unlocked before anything is sent.
    fn check_enabled(&mut self) -> Result<(), ControlError> {
        if !self.scope.allow_control {
            return Err(ControlError::Refused(
                "desktop control is off for this run. Start it with --allow-control to let the agent use the mouse and keyboard".into(),
            ));
        }
        if self.desktop.locked() {
            return Err(ControlError::Refused(
                "the screen is locked, so input would go to the lock screen. Nothing is sent until the person unlocks it".into(),
            ));
        }
        Ok(())
    }

    /// Refuses combinations that would take the next keystrokes outside the approved
    /// windows, and the stop hotkey the person uses to stop the run.
    fn check_keys(&self, action: &Action) -> Result<(), ControlError> {
        let Action::Key { combo } = action else {
            return Ok(());
        };
        let parsed = parse_combo(combo).map_err(ControlError::Failed)?;
        if parsed.leaves_window() {
            return Err(ControlError::Refused(format!(
                "{parsed} switches windows or opens system UI, which could send the next keys outside the approved windows"
            )));
        }
        if parse_combo(STOP_HOTKEY).is_ok_and(|stop| stop == parsed) {
            return Err(ControlError::Refused(format!(
                "{STOP_HOTKEY} is the stop hotkey, which is for the person, not the agent"
            )));
        }
        Ok(())
    }

    /// The window under a point must be in scope and the point must be inside its frame.
    /// `under` is the window the backend says is at the point, already resolved.
    fn check_point(
        &self,
        all: &[WindowInfo],
        x: i32,
        y: i32,
        under: Option<u64>,
    ) -> Result<(), ControlError> {
        let Some(w) = under.and_then(|id| all.iter().find(|w| w.id == id)) else {
            return Err(ControlError::Refused(format!(
                "({x}, {y}) is not on any approved window. Something else is on top there, such as a hidden overlay or a system window"
            )));
        };
        if !self.scope.approves(w, all) {
            return Err(ControlError::Refused(format!(
                "({x}, {y}) lands on \"{}\", which is not an approved window ({})",
                w.title,
                self.scope.describe()
            )));
        }
        if !w.bounds.contains(x, y) {
            return Err(ControlError::Refused(format!(
                "({x}, {y}) is outside the frame of \"{}\" ({})",
                w.title, w.bounds
            )));
        }
        Ok(())
    }

    /// The window list and the windows under each point, gathered in one go.
    ///
    /// A pointer action needs the list twice: once to decide whether the point is on an
    /// approved window, and once after the pointer has moved to see what really is under
    /// it. Enumerating every window on the desktop is the expensive part of that, so it
    /// is done once here and reused.
    fn snapshot_points(
        &mut self,
        action: &Action,
    ) -> Result<(Vec<WindowInfo>, Vec<Option<u64>>), ControlError> {
        let all = self.desktop.windows()?;
        let mut under = Vec::with_capacity(action.points().len());
        for (x, y) in action.points() {
            under.push(self.desktop.window_at_input(x, y)?);
        }
        Ok((all, under))
    }

    /// The keyboard half of the check, against a window list the caller already has.
    fn check_keyboard_target_in(
        &mut self,
        action: &Action,
        window: Option<u64>,
        all: &[WindowInfo],
    ) -> Result<(), ControlError> {
        if !action.uses_keyboard() {
            return Ok(());
        }
        let target = match window {
            Some(id) => Some(id),
            None => self.desktop.foreground()?,
        };
        let Some(target) = target else {
            return Err(ControlError::Refused(
                "no window has keyboard focus, so the keys would go nowhere approved".into(),
            ));
        };
        match all.iter().find(|w| w.id == target) {
            Some(w) if self.scope.approves(w, all) => {}
            Some(w) if self.desktop.window_passes_input(w.id).unwrap_or(false) => {}
            Some(w) => {
                return Err(ControlError::Refused(format!(
                    "keyboard focus is on \"{}\", which is not an approved window. Click an approved window first",
                    w.title
                )));
            }
            None => {
                return Err(ControlError::Refused(
                    "the window with keyboard focus is not on the window list".into(),
                ));
            }
        }
        Ok(())
    }

    /// Checks an action and does it. Keyboard actions go to `window` when given (brought
    /// to the front first) or to the window in front, which must be approved. A pointer
    /// action given a `window` lands on it or on a dialog or menu of it, or is refused,
    /// even when what covers it there is approved too.
    ///
    /// For a pointer action the pointer is moved to the point first, and what is under
    /// the pointer is checked again after it moves. A window that appears on top between
    /// the check and the press is caught, so the click never lands on it.
    pub fn perform(&mut self, action: &Action, window: Option<u64>) -> Result<(), ControlError> {
        self.listed = None;
        let all = self.raise_under_points(action)?;
        self.check_with_windows(action, window)?;
        if !action.uses_keyboard() {
            if let Some(id) = window {
                self.raise_for_points(action, id)?;
            }
            self.place_and_recheck(action, all)?;
            if let Some(id) = window {
                self.check_points_on(action, id)?;
            }
            return self.desktop.perform(action);
        }
        let target = match window {
            Some(id) => id,
            None => self
                .desktop
                .foreground()?
                .ok_or_else(|| ControlError::Refused("no window has keyboard focus".into()))?,
        };
        // A click-through, no-activate overlay does not steal keyboard input: keys go to
        // the game underneath, so focus is neither moved nor watched.
        let pass_through = self.desktop.window_passes_input(target).unwrap_or(false);
        if !pass_through {
            self.bring_to_front(target)?;
        }
        match action {
            Action::TypeText { text } => {
                let chars: Vec<char> = text.chars().collect();
                for chunk in chars.chunks(TYPE_CHUNK) {
                    self.check_stop()?;
                    self.check_enabled()?;
                    if !pass_through && self.desktop.foreground()? != Some(target) {
                        return Err(ControlError::Refused(
                            "another window came to the front while typing, so typing stopped"
                                .into(),
                        ));
                    }
                    let piece: String = chunk.iter().collect();
                    self.desktop.perform(&Action::TypeText { text: piece })?;
                }
                Ok(())
            }
            other => {
                self.check_stop()?;
                self.check_enabled()?;
                if !pass_through && self.desktop.foreground()? != Some(target) {
                    return Err(ControlError::Refused(
                        "another window came to the front, so the keys were not sent".into(),
                    ));
                }
                self.desktop.perform(other)
            }
        }
    }

    /// Moves the pointer to where the action aims and checks what is under it there.
    /// The backend's own `perform` moves again as part of the press, so this only
    /// settles the pointer and closes the gap between the check and the press.
    ///
    /// `all` is the window list from the check a moment ago. It is used again as long as
    /// the desktop still has the same number of windows, which is the normal case; a
    /// window that has just opened or closed makes a new list.
    fn place_and_recheck(
        &mut self,
        action: &Action,
        all: Vec<WindowInfo>,
    ) -> Result<(), ControlError> {
        if self.scope.full_desktop() || action.points().is_empty() {
            return Ok(());
        }
        let points = action.points();
        let (x, y) = points[0];
        self.desktop.perform(&Action::MouseMove { x, y })?;
        self.check_stop()?;
        let now = self.desktop.windows()?;
        let all = if now.len() == all.len() { all } else { now };
        for (x, y) in points {
            let under = self.desktop.window_at_input(x, y)?;
            self.check_point(&all, x, y, under)?;
        }
        Ok(())
    }

    /// When a pointer action aims inside an approved window that another window covers,
    /// brings the approved window to the front first. `check` then looks again at what is
    /// under each point, so this never lets a click land on the covering window.
    ///
    /// Returns the window list it read, which is still the right one when nothing had to
    /// be raised.
    fn raise_under_points(&mut self, action: &Action) -> Result<Vec<WindowInfo>, ControlError> {
        let Some(&(x, y)) = action.points().first() else {
            return Ok(Vec::new());
        };
        if !self.scope.allow_control || self.scope.full_desktop() || self.stop.is_stopped() {
            return Ok(Vec::new());
        }
        let all = self.desktop.windows()?;
        let candidates: Vec<u64> = all
            .iter()
            .filter(|w| !w.minimized && w.bounds.contains(x, y) && self.scope.approves(w, &all))
            .map(|w| w.id)
            .collect();
        let mut target = None;
        for id in candidates {
            if !self.desktop.window_passes_input(id).unwrap_or(false) {
                target = Some(id);
                break;
            }
        }
        if target.is_none() {
            target = all
                .iter()
                .find(|w| !w.minimized && w.bounds.contains(x, y) && self.scope.approves(w, &all))
                .map(|w| w.id);
        }
        let Some(target) = target else {
            return Ok(all);
        };
        if self.desktop.window_at_input(x, y)? == Some(target) {
            return Ok(all);
        }
        self.desktop.focus(target)?;
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(RAISE_SETTLE_MS);
        while self.desktop.window_at_input(x, y)? != Some(target)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(RAISE_POLL_MS));
        }
        Ok(Vec::new())
    }

    /// Brings `window` to the front when something else is under one of the points.
    fn raise_for_points(&mut self, action: &Action, window: u64) -> Result<(), ControlError> {
        self.window_by_id(window)?;
        if self.point_off(action, window)?.is_none() {
            return Ok(());
        }
        self.desktop.focus(window)?;
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(RAISE_SETTLE_MS);
        while self.point_off(action, window)?.is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(RAISE_POLL_MS));
        }
        self.check_points_on(action, window)
    }

    fn check_points_on(&mut self, action: &Action, window: u64) -> Result<(), ControlError> {
        match self.point_off(action, window)? {
            None => Ok(()),
            Some((x, y)) => Err(ControlError::Refused(format!(
                "({x}, {y}) is not on window {window}: another window, or nothing, is there. Take a screenshot of window {window} for current positions"
            ))),
        }
    }

    /// The first point of an action that is not on `window` or a window belonging to it.
    fn point_off(
        &mut self,
        action: &Action,
        window: u64,
    ) -> Result<Option<(i32, i32)>, ControlError> {
        let all = self.desktop.windows()?;
        for (x, y) in action.points() {
            let under = self.desktop.window_at_input(x, y)?;
            if !under.is_some_and(|id| owned_by(&all, id, window)) {
                return Ok(Some((x, y)));
            }
        }
        Ok(None)
    }

    fn bring_to_front(&mut self, window: u64) -> Result<(), ControlError> {
        if self.desktop.foreground()? == Some(window) || self.scope.full_desktop() {
            return Ok(());
        }
        self.desktop.focus(window)?;
        if self.desktop.foreground()? != Some(window) {
            return Err(ControlError::Refused(
                "Windows would not bring the approved window to the front, so the keys were not sent".into(),
            ));
        }
        Ok(())
    }
}

/// The part of a capture inside `region`, a rectangle of the desktop.
fn part_of(capture: &Capture, region: crate::Rect) -> Result<Capture, ControlError> {
    let area = capture.area;
    let part = region.intersect(&area).ok_or_else(|| {
        ControlError::Failed(format!(
            "the region {region} is outside what was captured ({area})"
        ))
    })?;
    if part == area {
        return Ok(capture.clone());
    }
    let local = crate::Rect::new(part.x - area.x, part.y - area.y, part.width, part.height);
    let frame = capture
        .frame
        .crop(local)
        .map_err(|e| ControlError::Failed(e.to_string()))?;
    Ok(Capture {
        frame,
        area: part,
        method: capture.method.clone(),
    })
}

/// Whether `window` is `owner` or is owned by it, directly or through other windows.
fn owned_by(all: &[WindowInfo], window: u64, owner: u64) -> bool {
    let mut at = Some(window);
    for _ in 0..8 {
        match at {
            Some(id) if id == owner => return true,
            Some(id) => at = all.iter().find(|w| w.id == id).and_then(|w| w.owner),
            None => break,
        }
    }
    false
}

/// Most windows an ambiguous title lists.
const AMBIGUOUS_SHOWN: usize = 8;

/// A title that fits several windows, with what tells them apart.
fn ambiguous(title: &str, fitting: &[WindowInfo]) -> ControlError {
    let listed: Vec<String> = fitting
        .iter()
        .take(AMBIGUOUS_SHOWN)
        .map(|w| {
            format!(
                "{} \"{}\" ({}x{} at {}, {}{})",
                w.id,
                w.title,
                w.bounds.width,
                w.bounds.height,
                w.bounds.x,
                w.bounds.y,
                if w.foreground { ", has focus" } else { "" }
            )
        })
        .collect();
    let more = fitting.len().saturating_sub(AMBIGUOUS_SHOWN);
    ControlError::Failed(format!(
        "\"{title}\" fits {} approved windows: {}{}. Give window_id with one of these ids, or the whole title",
        fitting.len(),
        listed.join("; "),
        if more > 0 {
            format!("; and {more} more")
        } else {
            String::new()
        }
    ))
}

/// The part of a capture that lies on the chosen monitor, or all of it when none is chosen.
fn clip_capture(capture: Capture, chosen: Option<crate::Rect>) -> Result<Capture, ControlError> {
    let Some(area) = chosen else {
        return Ok(capture);
    };
    // A monitor capture of the chosen monitor, or anything inside it, is unchanged.
    if capture.area.intersect(&area) == Some(capture.area) {
        return Ok(capture);
    }
    let Some((local, part)) = crate::clip_to_monitor(capture.area, area) else {
        return Err(ControlError::Refused(format!(
            "what was captured ({}) is outside the chosen monitor ({area})",
            capture.area
        )));
    };
    let frame = capture
        .frame
        .crop(local)
        .map_err(|e| ControlError::Failed(e.to_string()))?;
    Ok(Capture {
        frame,
        area: part,
        method: capture.method,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FakeDesktop, FakeWindow, Monitor, MouseButton, Rect};

    fn guard(scope: Scope) -> (Guard, FakeDesktop) {
        let desktop = FakeDesktop::new(vec![
            FakeWindow::new(1, "MakingRest Helper", Rect::new(100, 100, 400, 300)),
            FakeWindow::new(2, "Bank - Browser", Rect::new(600, 100, 400, 300)),
        ]);
        let probe = desktop.clone();
        (
            Guard::new(Box::new(desktop), scope, StopSignal::new()),
            probe,
        )
    }

    #[test]
    fn launch_installed_starts_only_the_declared_target_and_approves_its_process() {
        let (mut g, probe) = guard(helper_scope(true));
        // Nothing declared: refused before the backend is asked.
        probe.launches(FakeWindow::new(7, "Game", Rect::new(0, 0, 100, 100)));
        assert!(matches!(
            g.launch_installed(r"C:\Games\G\game.exe", &[]),
            Err(ControlError::Refused(_))
        ));
        probe.set_installed_target(crate::InstalledTarget {
            exe: Some(r"C:\Games\G\game.exe".into()),
            dir: None,
        });
        assert!(matches!(
            g.launch_installed(r"C:\Games\G\other.exe", &[]),
            Err(ControlError::Refused(_))
        ));
        assert!(probe.launched().is_empty());
        let pid = g.launch_installed(r"C:\Games\G\game.exe", &[]).unwrap();
        assert_eq!(pid, 1007);
        // Its window is now approved for the run.
        assert!(g.approved_windows().unwrap().iter().any(|w| w.id == 7));
        g.approve_launched(7).unwrap();
        // A stopped run starts nothing.
        g.stop_signal().request();
        assert!(matches!(
            g.launch_installed(r"C:\Games\G\game.exe", &[]),
            Err(ControlError::Stopped)
        ));
    }

    #[test]
    fn an_installed_target_covers_its_program_and_its_folder_only() {
        let t = crate::InstalledTarget {
            exe: Some(r"C:\Games\Game\bin\game.exe".into()),
            dir: Some(r"C:\Games\Game\".into()),
        };
        for ok in [
            r"C:\Games\Game\bin\game.exe",
            r"c:/games/game/bin/GAME.EXE",
            r"C:\Games\Game\tools\launcher.exe",
        ] {
            assert!(t.covers(ok), "{ok}");
        }
        for bad in [
            "",
            r"C:\Games\Game",
            r"C:\Games\Game\readme.txt",
            r"C:\Games\GameExtra\game.exe",
            r"C:\Games\Game\..\Other\x.exe",
            r"C:\Games\Game\.\x.exe",
            r"C:\Windows\System32\cmd.exe",
            r"\\server\share\Games\Game\game.exe",
            r"\\?\C:\Games\Game\bin\game.exe",
            r"\\.\C:\Games\Game\bin\game.exe",
            r"Games\Game\bin\game.exe",
            r"C:Games\Game\bin\game.exe",
            r"C:\Games\Game\bin\game.exe:stream",
        ] {
            assert!(!t.covers(bad), "{bad}");
        }
        let exe_only = crate::InstalledTarget {
            exe: Some(r"C:\Games\Game\bin\game.exe".into()),
            dir: None,
        };
        assert!(!exe_only.covers(r"C:\Games\Game\bin\helper.exe"));
        assert!(!crate::InstalledTarget::default().covers(r"C:\x\y.exe"));
    }

    fn helper_scope(control: bool) -> Scope {
        Scope {
            approvals: vec![Approval::Title("helper".into())],
            allow_control: control,
            ..Default::default()
        }
    }

    fn click(x: i32, y: i32) -> Action {
        Action::Click {
            x,
            y,
            button: MouseButton::Left,
            count: 1,
        }
    }

    #[test]
    fn the_stop_hotkey_is_refused_in_any_order() {
        let (mut g, _) = guard(helper_scope(true));
        for combo in ["ctrl+alt+backspace", "alt+ctrl+backspace", "Alt+Ctrl+Back"] {
            let err = g
                .check(
                    &Action::Key {
                        combo: combo.into(),
                    },
                    Some(1),
                )
                .unwrap_err();
            assert!(
                matches!(err, ControlError::Refused(m) if m.contains("stop hotkey")),
                "{combo}"
            );
        }
    }

    #[test]
    fn a_window_in_front_of_a_capture_is_painted_over() {
        // The bank page covers the right half of the helper.
        let desktop = FakeDesktop::new(vec![
            FakeWindow::new(2, "Bank - Browser", Rect::new(300, 100, 400, 300)),
            FakeWindow::new(1, "MakingRest Helper", Rect::new(100, 100, 400, 300)),
        ]);
        let mut g = Guard::new(Box::new(desktop), helper_scope(false), StopSignal::new());
        for target in [
            CaptureTarget::Window(1),
            CaptureTarget::Region(Rect::new(150, 150, 300, 100)),
        ] {
            let c = g.capture(&target).unwrap();
            let at = |x: i32, y: i32| {
                c.frame
                    .pixel((x - c.area.x) as u32, (y - c.area.y) as u32)
                    .unwrap()
            };
            assert_eq!(at(400, 200), MASK, "{target:?}: the bank page is hidden");
            assert_ne!(at(200, 200), MASK, "{target:?}: the helper still shows");
        }
    }

    #[test]
    fn a_recording_checks_and_blanks_each_frame_by_the_windows_of_its_time() {
        let times = [0, 60, 120].map(Duration::from_millis);
        let helper = CaptureTarget::Window(1);
        let paired = || {
            let desktop = FakeDesktop::new(vec![FakeWindow::new(
                1,
                "MakingRest Helper",
                Rect::new(100, 100, 400, 300),
            )])
            .paired();
            let probe = desktop.clone();
            let g = Guard::new(Box::new(desktop), helper_scope(false), StopSignal::new());
            (g, probe)
        };

        // The bank page covers the right half of the helper from the second frame on.
        let (mut g, probe) = paired();
        probe.change_later(
            Duration::from_millis(30),
            FakeWindow::new(2, "Bank - Browser", Rect::new(300, 100, 400, 300)),
        );
        let frames = g.record(&helper, &times).unwrap();
        assert_eq!((probe.recordings(), probe.captures()), (1, 3));
        let hidden: Vec<bool> = frames
            .iter()
            .map(|t| {
                assert_eq!(t.capture.area, Rect::new(100, 100, 400, 300));
                assert_ne!(t.capture.frame.pixel(100, 100).unwrap(), MASK);
                t.capture.frame.pixel(300, 100).unwrap() == MASK
            })
            .collect();
        assert_eq!(hidden, [false, true, true]);
        for (taken, due) in frames.iter().zip(times) {
            assert!(taken.at >= due, "{:?} for {due:?}", taken.at);
        }

        // The window turns into one that is not approved: none of the frames come back.
        let (mut g, probe) = paired();
        probe.change_later(
            Duration::from_millis(30),
            FakeWindow::new(1, "Bank - Browser", Rect::new(100, 100, 400, 300)),
        );
        assert!(matches!(
            g.record(&helper, &times),
            Err(ControlError::Refused(_))
        ));

        // What is not approved, and a stopped run, never get to the backend.
        let (mut g, probe) = guard(helper_scope(false));
        for target in [CaptureTarget::Window(2), CaptureTarget::Desktop] {
            assert!(matches!(
                g.record(&target, &times),
                Err(ControlError::Refused(_))
            ));
        }
        // This machine's own desktop has no recordings to give.
        assert!(matches!(
            g.record(&helper, &times),
            Err(ControlError::Unsupported(_))
        ));
        g.stop_signal().request();
        assert!(matches!(
            g.record(&helper, &times),
            Err(ControlError::Stopped)
        ));
        assert_eq!((probe.recordings(), probe.captures()), (0, 0));
    }

    #[test]
    fn a_covered_approved_window_is_raised_before_a_click() {
        let desktop = FakeDesktop::new(vec![
            FakeWindow::new(2, "Bank - Browser", Rect::new(0, 0, 800, 600)),
            FakeWindow::new(1, "MakingRest Helper", Rect::new(100, 100, 400, 300)),
        ]);
        let probe = desktop.clone();
        let mut g = Guard::new(Box::new(desktop), helper_scope(true), StopSignal::new());
        // Inside the helper's frame, but the browser is on top: the helper comes up first.
        g.perform(&click(150, 150), None).unwrap();
        assert_eq!(
            probe
                .actions()
                .iter()
                .filter(|a| !matches!(a, Action::MouseMove { .. }))
                .count(),
            1
        );
        // Outside the helper the browser stays on top and the click is refused.
        let err = g.perform(&click(700, 500), None).unwrap_err();
        assert!(matches!(err, ControlError::Refused(m) if m.contains("Bank")));
        assert_eq!(
            probe
                .actions()
                .iter()
                .filter(|a| !matches!(a, Action::MouseMove { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn control_needs_the_flag() {
        let (mut g, probe) = guard(helper_scope(false));
        let err = g.perform(&click(200, 200), None).unwrap_err();
        assert!(matches!(err, ControlError::Refused(m) if m.contains("--allow-control")));
        assert!(probe.actions().is_empty());
        assert!(g.capture(&CaptureTarget::Window(1)).is_ok());
    }

    #[test]
    fn clicks_outside_the_approved_window_are_refused() {
        let (mut g, probe) = guard(helper_scope(true));
        g.perform(&click(200, 200), None).unwrap();
        let other = g.perform(&click(700, 200), None).unwrap_err();
        assert!(matches!(&other, ControlError::Refused(m) if m.contains("Bank")));
        let nowhere = g.perform(&click(5, 5), None).unwrap_err();
        assert!(matches!(nowhere, ControlError::Refused(_)));
        let drag = Action::Drag {
            from_x: 200,
            from_y: 200,
            to_x: 700,
            to_y: 200,
        };
        assert!(g.perform(&drag, None).is_err());
        // Only the first click ever reached the desktop. Pointer moves are part of the
        // refused attempts, so only presses and drags count here.
        let presses: Vec<Action> = probe
            .actions()
            .into_iter()
            .filter(|a| !matches!(a, Action::MouseMove { .. }))
            .collect();
        assert_eq!(presses, vec![click(200, 200)]);
    }

    #[test]
    fn keys_go_only_to_approved_windows() {
        let (mut g, probe) = guard(helper_scope(true));
        probe.set_foreground(2);
        let typed = Action::TypeText {
            text: "hello".into(),
        };
        assert!(g.perform(&typed, None).is_err());
        g.perform(&typed, Some(1)).unwrap();
        assert_eq!(probe.text_of(1), "hello");
        assert_eq!(probe.text_of(2), "");
        for combo in ["win+r", "alt+tab", STOP_HOTKEY] {
            let err = g
                .perform(
                    &Action::Key {
                        combo: combo.into(),
                    },
                    Some(1),
                )
                .unwrap_err();
            assert!(matches!(err, ControlError::Refused(_)), "{combo}");
        }
        assert!(
            g.perform(
                &Action::Key {
                    combo: "nonsense+".into()
                },
                Some(1)
            )
            .is_err()
        );
    }

    #[test]
    fn typing_stops_when_focus_moves() {
        let (mut g, probe) = guard(helper_scope(true));
        probe.steal_focus_after_chars(2, 20);
        let long = Action::TypeText {
            text: "x".repeat(40),
        };
        let err = g.perform(&long, Some(1)).unwrap_err();
        assert!(matches!(err, ControlError::Refused(m) if m.contains("typing stopped")));
        assert!(probe.text_of(1).len() < 40);
    }

    #[test]
    fn captures_and_trees_stay_in_scope() {
        let (mut g, _) = guard(helper_scope(false));
        assert!(matches!(
            g.capture(&CaptureTarget::Window(2)),
            Err(ControlError::Refused(_))
        ));
        assert!(matches!(
            g.capture(&CaptureTarget::Desktop),
            Err(ControlError::Refused(_))
        ));
        assert!(
            g.capture(&CaptureTarget::Region(Rect::new(110, 110, 50, 50)))
                .is_ok()
        );
        assert!(
            g.capture(&CaptureTarget::Region(Rect::new(90, 110, 50, 50)))
                .is_err()
        );
        assert!(g.ui_tree(2, TreeLimits::default()).is_err());
        assert_eq!(g.pick_window(None).unwrap().id, 1);
        assert!(g.pick_window(Some("bank")).is_err());
        let mut full = guard(Scope {
            approvals: vec![Approval::FullDesktop],
            allow_control: true,
            ..Default::default()
        })
        .0;
        assert!(full.capture(&CaptureTarget::Desktop).is_ok());
        assert!(full.perform(&click(700, 200), None).is_ok());
    }

    #[test]
    fn placing_a_trees_elements_lists_the_windows_once() {
        let (mut g, probe) = guard(helper_scope(true));
        g.ui_tree(1, TreeLimits::default()).unwrap();
        for _ in 0..400 {
            assert_eq!(g.approved_windows().unwrap()[0].bounds.x, 100);
        }
        assert_eq!(probe.window_lists(), 1);
        // A window that moves is seen at once.
        probe.move_window(1, Rect::new(140, 100, 400, 300));
        assert_eq!(g.approved_windows().unwrap()[0].bounds.x, 140);
        assert_eq!(probe.window_lists(), 2);
    }

    #[test]
    fn a_kept_window_list_does_not_outlive_what_it_was_for() {
        let (mut g, probe) = guard(helper_scope(true));
        type Step = fn(&mut Guard);
        let steps: [Step; 5] = [
            |g| g.perform(&click(200, 200), None).unwrap(),
            |g| drop(g.capture(&CaptureTarget::Window(1)).unwrap()),
            |g| g.focus(1).unwrap(),
            |g| g.approve(Approval::Window(2)),
            |g| g.close_window(2).unwrap(),
        ];
        for step in steps {
            g.ui_tree(1, TreeLimits::default()).unwrap();
            step(&mut g);
            let before = probe.window_lists();
            g.approved_windows().unwrap();
            assert_eq!(probe.window_lists(), before + 1);
        }
        // Picking a window never uses the kept list, and an old list is not used at all.
        g.ui_tree(1, TreeLimits::default()).unwrap();
        let before = probe.window_lists();
        g.pick_window(None).unwrap();
        assert_eq!(probe.window_lists(), before + 1);
        g.listed.as_mut().unwrap().at -= LISTED_KEPT;
        g.approved_windows().unwrap();
        assert_eq!(probe.window_lists(), before + 2);
    }

    #[test]
    fn a_part_of_a_capture_keeps_its_place_on_the_desktop() {
        // A window that starts on a monitor left of the primary one.
        let mut frame = crate::Frame::solid(400, 300, [0, 0, 0, 255]);
        frame.fill(Rect::new(250, 40, 1, 1), [9, 9, 9, 255]);
        let capture = Capture {
            frame,
            area: Rect::new(-300, 100, 400, 300),
            method: "fake".into(),
        };
        let part = part_of(&capture, Rect::new(-50, 140, 2000, 50)).unwrap();
        assert_eq!(part.area, Rect::new(-50, 140, 150, 50));
        assert_eq!((part.frame.width, part.frame.height), (150, 50));
        assert_eq!(part.frame.pixel(0, 0), Some([9, 9, 9, 255]));
        let whole = part_of(&capture, Rect::new(-1000, 0, 5000, 5000)).unwrap();
        assert_eq!(whole, capture);
        assert!(part_of(&capture, Rect::new(500, 0, 50, 50)).is_err());
    }

    #[test]
    fn text_in_a_part_of_a_window_is_placed_on_the_desktop() {
        let mut game = FakeWindow::new(1, "Helper game", Rect::new(100, 100, 400, 300));
        game.drawn = vec![
            crate::TextLine {
                text: "PLAY".into(),
                bounds: Rect::new(110, 105, 60, 20),
            },
            crate::TextLine {
                text: "QUIT".into(),
                bounds: Rect::new(210, 305, 60, 20),
            },
        ];
        let desktop = FakeDesktop::new(vec![game]);
        let probe = desktop.clone();
        let mut g = Guard::new(Box::new(desktop), helper_scope(false), StopSignal::new());
        let at = |lines: Vec<crate::TextLine>| lines[0].bounds;
        assert_eq!(at(g.read_text(1).unwrap()), Rect::new(110, 105, 60, 20));
        let part = g.read_text_in(1, Rect::new(200, 300, 100, 50)).unwrap();
        assert_eq!((part.len(), part[0].text.as_str()), (1, "QUIT"));
        assert_eq!(at(part), Rect::new(210, 305, 60, 20));
        assert!(g.read_text_in(2, Rect::new(0, 0, 50, 50)).is_err());
        // A capture that has been made already is read without making another.
        let capture = g.capture(&CaptureTarget::Window(1)).unwrap();
        let captures = probe.captures();
        let region = Some(Rect::new(200, 300, 100, 50));
        assert_eq!(g.text_of(&capture, None).unwrap().len(), 2);
        assert_eq!(g.text_of(&capture, region).unwrap()[0].text, "QUIT");
        assert_eq!(probe.captures(), captures);
        g.stop_signal().request();
        assert_eq!(g.text_of(&capture, None), Err(ControlError::Stopped));
    }

    #[test]
    fn dialogs_of_approved_windows_are_in_scope() {
        let mut dialog = FakeWindow::new(3, "Save changes?", Rect::new(150, 150, 100, 50));
        dialog.info.owner = Some(1);
        let desktop = FakeDesktop::new(vec![
            dialog,
            FakeWindow::new(1, "MakingRest Helper", Rect::new(100, 100, 400, 300)),
        ]);
        let mut g = Guard::new(Box::new(desktop), helper_scope(true), StopSignal::new());
        assert!(g.perform(&click(152, 152), None).is_ok());
        assert_eq!(g.approved_windows().unwrap().len(), 2);
    }

    #[test]
    fn a_window_that_pops_up_under_the_pointer_gets_no_click() {
        let (mut g, probe) = guard(helper_scope(true));
        // The helper is where the click aims, but a window appears on top of it as the
        // pointer arrives, the way a notification or a dialog would.
        probe.pop_up_on_next_move(FakeWindow::new(
            9,
            "Update available",
            Rect::new(0, 0, 800, 600),
        ));
        let err = g.perform(&click(200, 200), None).unwrap_err();
        assert!(matches!(err, ControlError::Refused(m) if m.contains("Update available")));
        // The pointer move happened, the click did not.
        assert_eq!(probe.actions(), vec![Action::MouseMove { x: 200, y: 200 }]);
    }

    #[test]
    fn process_names_approve_every_window_of_that_app() {
        let mut notepad = FakeWindow::new(5, "notes.txt - Notepad", Rect::new(0, 0, 300, 200));
        notepad.info.process_name = "notepad.exe".into();
        let mut other = FakeWindow::new(6, "Bank - Browser", Rect::new(400, 0, 300, 200));
        other.info.process_name = "brave.exe".into();
        let mut unknown = FakeWindow::new(7, "Mystery", Rect::new(800, 0, 300, 200));
        unknown.info.process_name = String::new();
        let desktop = FakeDesktop::new(vec![notepad, other, unknown]);
        let probe = desktop.clone();
        let scope = Scope {
            approvals: vec![Approval::ProcessName("Notepad.EXE".into())],
            allow_control: true,
            ..Default::default()
        };
        let mut g = Guard::new(Box::new(desktop), scope, StopSignal::new());
        let approved = g.approved_windows().unwrap();
        assert_eq!(approved.len(), 1);
        assert_eq!(approved[0].id, 5);
        // A window whose process could not be read is never approved by name.
        assert!(g.pick_window(Some("Mystery")).is_err());
        g.perform(&click(10, 10), None).unwrap();
        assert!(g.perform(&click(410, 10), None).is_err());
        assert_eq!(probe.actions().len(), 2);
    }

    #[test]
    fn the_stop_signal_refuses_everything() {
        let (mut g, probe) = guard(helper_scope(true));
        g.stop_signal().request();
        assert_eq!(
            g.perform(&click(200, 200), None),
            Err(ControlError::Stopped)
        );
        assert_eq!(
            g.capture(&CaptureTarget::Window(1)).unwrap_err(),
            ControlError::Stopped
        );
        assert!(probe.actions().is_empty());
    }

    fn mon(index: usize, x: i32, y: i32, w: u32, h: u32, primary: bool) -> Monitor {
        Monitor {
            index,
            name: format!("M{index}"),
            friendly_name: String::new(),
            id: format!("id-{index}"),
            bounds: Rect::new(x, y, w, h),
            work_area: Rect::new(x, y, w, h),
            scale: 1.0,
            primary,
        }
    }

    /// Two monitors side by side, the left one primary, with the full desktop approved.
    fn two_monitors(choice: crate::MonitorChoice) -> (Guard, FakeDesktop) {
        let desktop = FakeDesktop::new(vec![
            FakeWindow::new(1, "Left app", Rect::new(100, 100, 400, 300)),
            FakeWindow::new(2, "Right app", Rect::new(1900, 100, 400, 300)),
        ]);
        desktop.set_monitors(vec![
            mon(0, 0, 0, 1600, 1000, true),
            mon(1, 1600, 0, 1600, 1000, false),
        ]);
        let probe = desktop.clone();
        let scope = Scope {
            approvals: vec![Approval::FullDesktop],
            allow_control: true,
            monitor: choice,
        };
        (
            Guard::new(Box::new(desktop), scope, StopSignal::new()),
            probe,
        )
    }

    #[test]
    fn input_outside_the_chosen_monitor_is_refused() {
        let (mut g, probe) = two_monitors(crate::MonitorChoice::Primary);
        assert!(g.perform(&click(300, 200), None).is_ok());
        let err = g.perform(&click(2000, 200), None).unwrap_err();
        assert!(matches!(err, ControlError::Refused(_)), "{err}");
        assert!(
            err.to_string().contains("outside the chosen monitor"),
            "{err}"
        );
        assert_eq!(probe.actions().len(), 1);

        let (mut g, _) = two_monitors(crate::MonitorChoice::Id("id-1".into()));
        assert!(g.perform(&click(2000, 200), None).is_ok());
        assert!(g.perform(&click(300, 200), None).is_err());

        let (mut g, _) = two_monitors(crate::MonitorChoice::All);
        assert!(g.perform(&click(300, 200), None).is_ok());
        assert!(g.perform(&click(2000, 200), None).is_ok());
    }

    #[test]
    fn desktop_captures_cover_only_the_chosen_monitor() {
        let (mut g, _) = two_monitors(crate::MonitorChoice::Primary);
        let c = g.capture(&CaptureTarget::Desktop).unwrap();
        assert_eq!(c.area, Rect::new(0, 0, 1600, 1000));
        let (mut g, _) = two_monitors(crate::MonitorChoice::Id("1".into()));
        let c = g.capture(&CaptureTarget::Desktop).unwrap();
        assert_eq!(c.area, Rect::new(1600, 0, 1600, 1000));
        let (mut g, _) = two_monitors(crate::MonitorChoice::All);
        let c = g.capture(&CaptureTarget::Desktop).unwrap();
        assert_eq!(c.area, Rect::new(0, 0, 3200, 1000));
    }

    /// A 150 percent monitor left of the primary and a 100 percent one above it, listed
    /// before the primary as Windows sometimes does. One window crosses each edge, and one
    /// is wholly on the left monitor, in front.
    fn left_and_top(choice: crate::MonitorChoice, approvals: Vec<Approval>) -> Guard {
        let desktop = FakeDesktop::new(vec![
            FakeWindow::new(1, "Game log", Rect::new(-1500, 200, 400, 300)),
            FakeWindow::new(2, "Game", Rect::new(-150, 100, 400, 300)),
            FakeWindow::new(3, "Editor", Rect::new(700, -120, 400, 300)),
        ]);
        let mut left = mon(0, -2560, -200, 2560, 1440, false);
        left.scale = 1.5;
        desktop.set_monitors(vec![
            left,
            mon(1, 0, -1080, 1920, 1080, false),
            mon(2, 0, 0, 1920, 1080, true),
        ]);
        let scope = Scope {
            approvals,
            allow_control: false,
            monitor: choice,
        };
        Guard::new(Box::new(desktop), scope, StopSignal::new())
    }

    /// What `area` looks like when the whole desktop is captured and cut by hand.
    fn expected_pixels(area: Rect) -> crate::Frame {
        let mut all = left_and_top(crate::MonitorChoice::All, vec![Approval::FullDesktop]);
        let whole = all.capture(&CaptureTarget::Desktop).unwrap();
        assert_eq!((whole.area.x, whole.area.y), (-2560, -1080));
        whole
            .frame
            .crop(Rect::new(
                area.x - whole.area.x,
                area.y - whole.area.y,
                area.width,
                area.height,
            ))
            .unwrap()
    }

    #[test]
    fn captures_show_the_right_pixels_of_monitors_at_negative_positions() {
        for (choice, target, area) in [
            (
                "primary",
                CaptureTarget::Desktop,
                Rect::new(0, 0, 1920, 1080),
            ),
            (
                "0",
                CaptureTarget::Desktop,
                Rect::new(-2560, -200, 2560, 1440),
            ),
            ("1", CaptureTarget::Desktop, Rect::new(0, -1080, 1920, 1080)),
            // Windows over an edge are cut to the chosen side of it.
            (
                "primary",
                CaptureTarget::Window(2),
                Rect::new(0, 100, 250, 300),
            ),
            (
                "0",
                CaptureTarget::Window(2),
                Rect::new(-150, 100, 150, 300),
            ),
            (
                "all",
                CaptureTarget::Window(2),
                Rect::new(-150, 100, 400, 300),
            ),
            (
                "primary",
                CaptureTarget::Window(3),
                Rect::new(700, 0, 400, 180),
            ),
            (
                "1",
                CaptureTarget::Window(3),
                Rect::new(700, -120, 400, 120),
            ),
            (
                "0",
                CaptureTarget::Region(Rect::new(-100, 150, 200, 100)),
                Rect::new(-100, 150, 100, 100),
            ),
        ] {
            let mut g = left_and_top(
                crate::MonitorChoice::parse(choice),
                vec![Approval::FullDesktop],
            );
            let c = g.capture(&target).unwrap();
            assert_eq!(c.area, area, "{choice} {target:?}");
            assert!(
                c.frame == expected_pixels(area),
                "{choice} {target:?}: the pixels are of another place"
            );
        }
        let mut g = left_and_top(crate::MonitorChoice::Primary, vec![Approval::FullDesktop]);
        for target in [
            CaptureTarget::Window(1),
            CaptureTarget::Monitor(0),
            CaptureTarget::Region(Rect::new(-500, 0, 100, 100)),
        ] {
            assert!(
                matches!(g.capture(&target), Err(ControlError::Refused(_))),
                "{target:?} is on another monitor"
            );
        }
    }

    #[test]
    fn a_window_on_the_chosen_monitor_is_picked_over_one_that_is_not() {
        let game = || vec![Approval::Title("game".into())];
        let pick = |choice: &str, title| {
            left_and_top(crate::MonitorChoice::parse(choice), game())
                .pick_window(title)
                .unwrap()
                .id
        };
        // "Game log" is in front, but wholly on the left monitor.
        assert_eq!(pick("primary", None), 2);
        assert_eq!(pick("primary", Some("game")), 2);
        assert_eq!(pick("0", None), 1);
        assert_eq!(pick("all", None), 1);
        // Named outright it is still the one meant, and the capture says why it cannot be.
        assert_eq!(pick("primary", Some("game log")), 1);
    }

    /// Two windows of one app with the same title, the second partly under the first, and
    /// a dialog the first one owns.
    fn twins() -> (Guard, FakeDesktop) {
        let mut dialog = FakeWindow::new(3, "Save changes?", Rect::new(120, 320, 100, 60));
        dialog.info.owner = Some(1);
        let desktop = FakeDesktop::new(vec![
            FakeWindow::new(1, "Notes", Rect::new(100, 100, 400, 300)),
            dialog,
            FakeWindow::new(2, "Notes", Rect::new(300, 200, 400, 300)),
            FakeWindow::new(4, "Bank", Rect::new(1000, 100, 200, 200)),
        ]);
        let probe = desktop.clone();
        let scope = Scope {
            approvals: vec![Approval::Title("notes".into())],
            allow_control: true,
            ..Default::default()
        };
        (
            Guard::new(Box::new(desktop), scope, StopSignal::new()),
            probe,
        )
    }

    #[test]
    fn a_title_that_fits_several_windows_is_an_error_that_lists_them() {
        let (mut g, _) = twins();
        let why = g.pick_window(Some("note")).unwrap_err().to_string();
        assert!(why.contains("fits 2 approved windows"), "{why}");
        assert!(why.contains("1 \"Notes\" (400x300 at 100, 100"), "{why}");
        assert!(why.contains("2 \"Notes\" (400x300 at 300, 200"), "{why}");
        assert!(why.contains("window_id"), "{why}");
        // Without a title the front most one is still meant.
        assert_eq!(g.pick_window(None).unwrap().id, 1);
        // The whole title of one window means it, though another contains it too.
        let mut g = left_and_top(
            crate::MonitorChoice::All,
            vec![Approval::Title("game".into())],
        );
        assert_eq!(g.pick_window(Some("GAME")).unwrap().id, 2);
        assert_eq!(g.pick_window(Some("game l")).unwrap().id, 1);
        assert!(g.pick_window(Some("gam")).is_err());
    }

    #[test]
    fn windows_are_found_by_exact_id_only_when_approved() {
        let (mut g, _) = twins();
        assert_eq!(g.window_by_id(2).unwrap().bounds.x, 300);
        assert_eq!(g.window_by_id(3).unwrap().title, "Save changes?");
        let other = g.window_by_id(4).unwrap_err();
        assert!(matches!(&other, ControlError::Refused(m) if !m.contains("Bank")));
        assert!(matches!(g.window_by_id(9), Err(ControlError::NotFound(_))));
        assert!(g.belongs_to(3, 1).unwrap() && !g.belongs_to(3, 2).unwrap());
    }

    #[test]
    fn a_click_aimed_at_a_window_lands_on_it_and_not_on_another_approved_one() {
        // (350, 250) is on both. Window 1 is in front there.
        let (mut g, mut probe) = twins();
        g.perform(&click(350, 250), Some(1)).unwrap();
        assert_eq!(probe.window_at(350, 250).unwrap(), Some(1));
        g.perform(&click(350, 250), Some(2)).unwrap();
        assert_eq!(probe.window_at(350, 250).unwrap(), Some(2), "raised first");
        // Points off the window are refused though the window there is approved.
        let presses = |p: &FakeDesktop| {
            p.actions()
                .iter()
                .filter(|a| matches!(a, Action::Click { .. }))
                .count()
        };
        assert_eq!(presses(&probe), 2);
        let err = g.perform(&click(110, 110), Some(2)).unwrap_err();
        assert!(matches!(err, ControlError::Refused(m) if m.contains("not on window 2")));
        assert!(g.perform(&click(1050, 150), Some(4)).is_err());
        assert_eq!(presses(&probe), 2);
        // The same holds with the whole desktop approved.
        g.approve(Approval::FullDesktop);
        assert!(g.perform(&click(110, 110), Some(2)).is_err());
        assert_eq!(presses(&probe), 2);
        // A dialog belongs to the window that opened it.
        probe.set_foreground(3);
        assert_eq!(g.front_dialog(1).unwrap(), Some(3));
        assert_eq!(g.front_dialog(2).unwrap(), None);
    }
}
