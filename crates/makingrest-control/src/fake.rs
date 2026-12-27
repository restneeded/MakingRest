//! A desktop that exists only in memory, for tests and CI.
//!
//! It has windows with a text field each, a keyboard focus, and a frame it draws on
//! request, so the guard, the agent tools, and the drive demo can be tested on a machine
//! with no display. Clones share the same state, so a test can keep one clone as a probe
//! while the guard owns the other.

use crate::{
    Action, Capture, CaptureTarget, ControlError, Desktop, Frame, Key, Monitor, Rect, StopSignal,
    TimedCapture, TreeLimits, UiNode, WindowInfo, parse_combo, record_frames,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

const TITLE_BAR: u32 = 24;

#[derive(Debug, Clone)]
pub struct FakeWindow {
    pub info: WindowInfo,
    /// What has been typed into the window's text field.
    pub text: String,
    /// Text the window draws itself, on the desktop, the way a game draws its menus.
    /// A window with drawn text exposes no accessibility tree beyond itself.
    pub drawn: Vec<crate::TextLine>,
    /// More elements in the window's tree, after its text field and Done button.
    pub more: Vec<UiNode>,
}

impl FakeWindow {
    pub fn new(id: u64, title: &str, bounds: Rect) -> Self {
        Self {
            info: WindowInfo {
                id,
                title: title.into(),
                process_id: 1000 + id as u32,
                process_name: "fake.exe".into(),
                bounds,
                minimized: false,
                foreground: false,
                owner: None,
            },
            text: String::new(),
            drawn: Vec::new(),
            more: Vec::new(),
        }
    }

    /// Where the text field sits, inside the window under its title bar.
    pub fn field(&self) -> Rect {
        let b = self.info.bounds;
        Rect::new(
            b.x + 10,
            b.y + TITLE_BAR as i32 + 10,
            b.width.saturating_sub(20),
            b.height.saturating_sub(TITLE_BAR + 60),
        )
    }

    /// Where the Done button sits, at the bottom right. Clicking it closes the window,
    /// the way the helper does.
    pub fn close_button(&self) -> Rect {
        let b = self.info.bounds;
        Rect::new(b.right() - 90, b.bottom() - 40, 80, 30)
    }
}

#[derive(Debug, Default)]
struct State {
    /// Front to back.
    windows: Vec<FakeWindow>,
    foreground: Option<u64>,
    actions: Vec<Action>,
    /// Windows closed so far and the text they held.
    closed: Vec<(u64, String)>,
    /// (window, characters): after that many typed characters, focus moves to the window.
    steal_after: Option<(u64, usize)>,
    /// A window that appears on top the next time the pointer moves.
    pop_up: Option<FakeWindow>,
    typed: usize,
    selected_all: bool,
    screen: Rect,
    monitors: Vec<Monitor>,
    /// The window the last capture was of and the capture's size, for read_text.
    last_captured: Option<u64>,
    last_size: (u32, u32),
    /// The size of every frame text was read from.
    text_reads: Vec<(u32, u32)>,
    /// Element trees read so far.
    tree_reads: u32,
    /// Times every window was listed.
    window_lists: u32,
    /// Frames drawn so far. Answers from the kept frame are not counted.
    captures: u32,
    /// Recordings a paired fake was asked for in one exchange, and whether it is an older
    /// one that cannot make them.
    recordings: u32,
    no_recordings: bool,
    /// Every frame drawn differs from the one before it.
    animating: bool,
    /// Why every capture fails.
    capture_error: Option<String>,
    /// From which capture on every one fails, and with what message.
    capture_error_from: Option<(u32, String)>,
    /// How long each of those takes to fail.
    capture_error_takes: Duration,
    /// How long every capture and every tree read takes, and whether a tree read stops
    /// when the caller cannot wait longer.
    capture_takes: Duration,
    tree_takes: Duration,
    trees_stop_in_time: bool,
    /// Draws over every captured frame, given how many there have been.
    draw_over: Option<fn(u32, &mut Frame)>,
    /// How long after the next click the window shows what it did, and when that is.
    change_after_click: Option<Duration>,
    changes_at: Option<Instant>,
    /// Keep the last frame this long and answer `capture` with it, as the Windows
    /// backend does for frames read off the screen.
    keep_frames: Option<Duration>,
    kept: Option<(CaptureTarget, Instant, Capture)>,
    /// Windows that appear, or take the place of the one with their id, at a set time.
    later: Vec<(Instant, FakeWindow)>,
    /// Windows programs started with `launch_program` show, in order. With none, the
    /// fake is this machine and leaves starting programs to the caller.
    launches: Vec<FakeWindow>,
    /// Every program started, with its arguments.
    launched: Vec<(std::path::PathBuf, Vec<String>)>,
    /// Windows let take input with `approve_launched`, in order.
    launch_approvals: Vec<u64>,
    /// Programs ended with `end_program`.
    ended: Vec<u32>,
    /// What `installed_target` says.
    installed: Option<crate::InstalledTarget>,
}

#[derive(Debug, Clone)]
pub struct FakeDesktop {
    state: Rc<RefCell<State>>,
    /// What `backend` says: "fake", or "remote" for a stand-in paired desktop.
    backend: &'static str,
}

impl FakeDesktop {
    /// Windows are given front to back. The first one starts with keyboard focus.
    pub fn new(windows: Vec<FakeWindow>) -> Self {
        let foreground = windows.first().map(|w| w.info.id);
        Self {
            state: Rc::new(RefCell::new(State {
                windows,
                foreground,
                screen: Rect::new(0, 0, 1600, 1000),
                monitors: Vec::new(),
                ..State::default()
            })),
            backend: "fake",
        }
    }

    /// Makes the fake stand in for a paired desktop on another machine: its backend is
    /// "remote", as the paired agent's is. Clones made after this say so too.
    pub fn paired(mut self) -> Self {
        self.backend = "remote";
        self
    }

    /// Gives the fake desktop a monitor layout, for tests of monitor choice.
    pub fn set_monitors(&self, monitors: Vec<Monitor>) {
        let mut s = self.state.borrow_mut();
        // The fake screen grows to cover every monitor in the layout.
        for m in &monitors {
            s.screen = s.screen.union(&m.bounds);
        }
        s.monitors = monitors;
    }

    /// How many element trees have been read.
    pub fn tree_reads(&self) -> u32 {
        self.state.borrow().tree_reads
    }

    /// The width and height of every frame text has been read from, in order.
    pub fn text_reads(&self) -> Vec<(u32, u32)> {
        self.state.borrow().text_reads.clone()
    }

    /// How many frames have been drawn for captures.
    pub fn captures(&self) -> u32 {
        self.state.borrow().captures
    }

    /// How many recordings `record` made. Only a `paired` fake makes any.
    pub fn recordings(&self) -> u32 {
        self.state.borrow().recordings
    }

    /// Makes a `paired` fake one whose agent cannot record, as an older one cannot.
    pub fn refuse_recordings(&self) {
        self.state.borrow_mut().no_recordings = true;
    }

    /// Makes every capture show something else, the way a game or a video does.
    pub fn set_animating(&self, on: bool) {
        self.state.borrow_mut().animating = on;
    }

    /// Makes every capture fail with this message, or work again.
    pub fn fail_captures(&self, why: Option<&str>) {
        self.state.borrow_mut().capture_error = why.map(str::to_string);
    }

    /// Makes every capture after the next `count` fail with this message.
    pub fn fail_captures_after(&self, count: u32, why: &str) {
        let mut s = self.state.borrow_mut();
        s.capture_error_from = Some((s.captures + count, why.to_string()));
    }

    /// `fail_captures_after`, with each failing capture taking this long, so a test can
    /// have one outlast a deadline however slowly the captures before it ran.
    pub fn fail_captures_slowly_after(&self, count: u32, why: &str, takes: Duration) {
        self.fail_captures_after(count, why);
        self.state.borrow_mut().capture_error_takes = takes;
    }

    /// Makes every capture take this long.
    pub fn slow_captures(&self, takes: Duration) {
        self.state.borrow_mut().capture_takes = takes;
    }

    /// Makes every tree read take this long, the way an app that is slow to answer does.
    /// With `stops_in_time` a read for a caller that cannot wait that long gives the bare
    /// window when its time is up. Without it the caller waits for all of it.
    pub fn slow_trees(&self, takes: Duration, stops_in_time: bool) {
        let mut s = self.state.borrow_mut();
        s.tree_takes = takes;
        s.trees_stop_in_time = stops_in_time;
    }

    /// Draws over every captured frame from now on, given its number, for a small
    /// animation or for noise.
    pub fn draw_over(&self, draw: fn(u32, &mut Frame)) {
        self.state.borrow_mut().draw_over = Some(draw);
    }

    /// The window changes this long after the next click, the way an app that takes a
    /// moment to react does.
    pub fn change_after_click(&self, delay: Duration) {
        self.state.borrow_mut().change_after_click = Some(delay);
    }

    /// After `delay` this window appears on top with keyboard focus, or takes the place of
    /// the one with its id, the way a loading app gets to its next screen. It is seen from
    /// the next capture on.
    pub fn change_later(&self, delay: Duration, window: FakeWindow) {
        let mut s = self.state.borrow_mut();
        s.later.push((Instant::now() + delay, window));
    }

    /// Answers `capture` with the last frame until it is this old or an action is
    /// performed, as a backend that keeps frames does.
    pub fn keep_frames(&self, kept_for: Duration) {
        self.state.borrow_mut().keep_frames = Some(kept_for);
    }

    /// How many times every window has been listed.
    pub fn window_lists(&self) -> u32 {
        self.state.borrow().window_lists
    }

    /// Moves a window, the way a person dragging it would.
    pub fn move_window(&self, id: u64, bounds: Rect) {
        let mut s = self.state.borrow_mut();
        if let Some(w) = s.windows.iter_mut().find(|w| w.info.id == id) {
            w.info.bounds = bounds;
        }
    }

    pub fn actions(&self) -> Vec<Action> {
        self.state.borrow().actions.clone()
    }

    pub fn text_of(&self, id: u64) -> String {
        let s = self.state.borrow();
        s.windows
            .iter()
            .find(|w| w.info.id == id)
            .map(|w| w.text.clone())
            .or_else(|| {
                s.closed
                    .iter()
                    .find(|(c, _)| *c == id)
                    .map(|(_, t)| t.clone())
            })
            .unwrap_or_default()
    }

    pub fn closed(&self) -> Vec<(u64, String)> {
        self.state.borrow().closed.clone()
    }

    pub fn window(&self, id: u64) -> Option<FakeWindow> {
        self.state
            .borrow()
            .windows
            .iter()
            .find(|w| w.info.id == id)
            .cloned()
    }

    pub fn set_foreground(&self, id: u64) {
        self.state.borrow_mut().foreground = Some(id);
    }

    /// After `chars` more typed characters, keyboard focus jumps to `window`, the way it
    /// would if a person clicked somewhere else.
    pub fn steal_focus_after_chars(&self, window: u64, chars: usize) {
        let mut s = self.state.borrow_mut();
        let at = s.typed + chars;
        s.steal_after = Some((window, at));
    }

    /// The next time the pointer moves, this window appears on top of everything, the way
    /// a notification or a dialog popping up would.
    pub fn pop_up_on_next_move(&self, window: FakeWindow) {
        self.state.borrow_mut().pop_up = Some(window);
    }

    /// Makes the fake a desktop on another machine, such as a paired one, that starts
    /// programs itself: the next `launch_program` shows this window on top with focus and
    /// returns its process id.
    pub fn launches(&self, window: FakeWindow) {
        self.state.borrow_mut().launches.push(window);
    }

    /// Every program `launch_program` started, with its arguments.
    pub fn launched(&self) -> Vec<(std::path::PathBuf, Vec<String>)> {
        self.state.borrow().launched.clone()
    }

    /// The windows `approve_launched` let take input, in order.
    pub fn launch_approvals(&self) -> Vec<u64> {
        self.state.borrow().launch_approvals.clone()
    }

    /// The programs `end_program` ended.
    pub fn ended(&self) -> Vec<u32> {
        self.state.borrow().ended.clone()
    }

    /// Declares the installed program or game folder `launch_installed` may start, the
    /// way a paired desktop's session does. Its windows come from `launches`.
    pub fn set_installed_target(&self, target: crate::InstalledTarget) {
        self.state.borrow_mut().installed = Some(target);
    }

    fn raise(s: &mut State, id: u64) {
        if let Some(i) = s.windows.iter().position(|w| w.info.id == id) {
            let w = s.windows.remove(i);
            s.windows.insert(0, w);
            s.foreground = Some(id);
        }
    }

    fn color(id: u64) -> [u8; 4] {
        let palette = [
            [244, 241, 234, 255],
            [220, 230, 242, 255],
            [232, 222, 240, 255],
            [222, 240, 226, 255],
        ];
        palette[(id as usize) % palette.len()]
    }

    /// The color a line of drawn text is painted in, which tells `read_text` what it is.
    fn ink(window: u64, index: usize, text: &str) -> [u8; 4] {
        let sum = text
            .bytes()
            .fold(0u32, |sum, b| (sum * 31 + b as u32) % 9973);
        [130 + (sum % 120) as u8, window as u8, index as u8, 255]
    }

    fn draw(s: &State) -> Frame {
        let screen = s.screen;
        let mut frame = Frame::solid(screen.width, screen.height, [24, 26, 32, 255]);
        let local = |r: Rect| Rect::new(r.x - screen.x, r.y - screen.y, r.width, r.height);
        for w in s.windows.iter().rev() {
            let b = w.info.bounds;
            frame.fill(local(b), Self::color(w.info.id));
            frame.fill(
                local(Rect::new(b.x, b.y, b.width, TITLE_BAR)),
                [60, 60, 70, 255],
            );
            let field = w.field();
            let changed = s.changes_at.is_some_and(|at| Instant::now() >= at);
            let paper = if s.animating {
                [30, 95, 160, 225][s.captures as usize % 4]
            } else if changed {
                120
            } else {
                255
            };
            frame.fill(local(field), [paper, paper, paper, 255]);
            // Each typed character becomes a small dark block, wrapping at the field edge.
            let per_row = (field.width / 8).max(1) as usize;
            for (i, c) in w.text.chars().filter(|c| *c != '\n').enumerate() {
                let (row, col) = ((i / per_row) as i32, (i % per_row) as i32);
                let shade = 40 + (c as u32 % 80) as u8;
                frame.fill(
                    local(Rect::new(
                        field.x + 4 + col * 8,
                        field.y + 4 + row * 16,
                        6,
                        12,
                    )),
                    [shade, shade, shade, 255],
                );
            }
            frame.fill(local(w.close_button()), [90, 110, 160, 255]);
            for (i, line) in w.drawn.iter().enumerate() {
                frame.fill(local(line.bounds), Self::ink(w.info.id, i, &line.text));
            }
        }
        frame
    }

    fn type_into_front(s: &mut State, text: &str) -> Result<(), ControlError> {
        for c in text.chars() {
            if let Some((window, at)) = s.steal_after
                && s.typed >= at
            {
                s.steal_after = None;
                Self::raise(s, window);
            }
            let front = s.foreground;
            let Some(w) = s.windows.iter_mut().find(|w| Some(w.info.id) == front) else {
                return Err(ControlError::Failed("no window has focus".into()));
            };
            if s.selected_all {
                w.text.clear();
                s.selected_all = false;
            }
            w.text.push(c);
            s.typed += 1;
        }
        Ok(())
    }
}

impl Desktop for FakeDesktop {
    fn backend(&self) -> &str {
        self.backend
    }

    fn monitors(&mut self) -> Result<Vec<Monitor>, ControlError> {
        let s = self.state.borrow();
        if !s.monitors.is_empty() {
            return Ok(s.monitors.clone());
        }
        Ok(vec![Monitor {
            index: 0,
            name: "FAKE1".into(),
            friendly_name: "Fake monitor".into(),
            id: "fake-1".into(),
            bounds: s.screen,
            work_area: s.screen,
            scale: 1.0,
            primary: true,
        }])
    }

    fn windows(&mut self) -> Result<Vec<WindowInfo>, ControlError> {
        self.state.borrow_mut().window_lists += 1;
        let s = self.state.borrow();
        Ok(s.windows
            .iter()
            .map(|w| {
                let mut info = w.info.clone();
                info.foreground = s.foreground == Some(info.id);
                info
            })
            .collect())
    }

    fn window_bounds(&mut self, window: u64) -> Result<Option<Rect>, ControlError> {
        Ok(self.window(window).map(|w| w.info.bounds))
    }

    fn window_at(&mut self, x: i32, y: i32) -> Result<Option<u64>, ControlError> {
        Ok(self
            .state
            .borrow()
            .windows
            .iter()
            .find(|w| w.info.bounds.contains(x, y))
            .map(|w| w.info.id))
    }

    fn foreground(&mut self) -> Result<Option<u64>, ControlError> {
        Ok(self.state.borrow().foreground)
    }

    fn focus(&mut self, window: u64) -> Result<(), ControlError> {
        let mut s = self.state.borrow_mut();
        if !s.windows.iter().any(|w| w.info.id == window) {
            return Err(ControlError::NotFound(format!("window {window}")));
        }
        Self::raise(&mut s, window);
        Ok(())
    }

    fn capture(&mut self, target: &CaptureTarget) -> Result<Capture, ControlError> {
        {
            let mut s = self.state.borrow_mut();
            while let Some(i) = s.later.iter().position(|(at, _)| Instant::now() >= *at) {
                let (_, window) = s.later.remove(i);
                let id = window.info.id;
                if let Some(old) = s.windows.iter_mut().find(|w| w.info.id == id) {
                    *old = window;
                } else {
                    s.windows.insert(0, window);
                    s.foreground = Some(id);
                }
            }
            s.last_captured = match target {
                CaptureTarget::Window(id) => Some(*id),
                _ => None,
            };
            if let (Some(kept_for), Some((of, at, kept))) = (s.keep_frames, &s.kept)
                && of == target
                && at.elapsed() < kept_for
            {
                let kept = kept.clone();
                s.last_size = (kept.frame.width, kept.frame.height);
                return Ok(kept);
            }
            s.captures += 1;
            std::thread::sleep(s.capture_takes);
            if let Some(why) = &s.capture_error {
                return Err(ControlError::Failed(why.clone()));
            }
            if let Some((_, why)) = s.capture_error_from.as_ref().filter(|f| s.captures > f.0) {
                std::thread::sleep(s.capture_error_takes);
                return Err(ControlError::Failed(why.clone()));
            }
        }
        let s = self.state.borrow();
        let frame = Self::draw(&s);
        let area = match target {
            CaptureTarget::Monitor(n) if !s.monitors.is_empty() => s
                .monitors
                .iter()
                .find(|m| m.index == *n)
                .map(|m| m.bounds)
                .ok_or_else(|| ControlError::NotFound(format!("monitor {n}")))?,
            CaptureTarget::Desktop | CaptureTarget::Monitor(0) => s.screen,
            CaptureTarget::Monitor(n) => {
                return Err(ControlError::NotFound(format!("monitor {n}")));
            }
            CaptureTarget::Window(id) => s
                .windows
                .iter()
                .find(|w| w.info.id == *id)
                .map(|w| w.info.bounds)
                .ok_or_else(|| ControlError::NotFound(format!("window {id}")))?,
            CaptureTarget::Region(r) => *r,
        };
        let area = area
            .intersect(&s.screen)
            .ok_or_else(|| ControlError::Failed("the area is off screen".into()))?;
        let mut frame = frame
            .crop(Rect::new(
                area.x - s.screen.x,
                area.y - s.screen.y,
                area.width,
                area.height,
            ))
            .map_err(|e| ControlError::Failed(e.to_string()))?;
        if let Some(draw) = s.draw_over {
            draw(s.captures, &mut frame);
        }
        let capture = Capture {
            frame,
            area,
            method: "fake".into(),
        };
        drop(s);
        let mut s = self.state.borrow_mut();
        s.last_size = (capture.frame.width, capture.frame.height);
        if s.keep_frames.is_some() {
            s.kept = Some((target.clone(), Instant::now(), capture.clone()));
        }
        Ok(capture)
    }

    fn capture_fresh(&mut self, target: &CaptureTarget) -> Result<Capture, ControlError> {
        self.state.borrow_mut().kept = None;
        self.capture(target)
    }

    fn record(
        &mut self,
        target: &CaptureTarget,
        due: &[Duration],
        stop: &StopSignal,
    ) -> Result<Vec<TimedCapture>, ControlError> {
        if self.backend != "remote" || self.state.borrow().no_recordings {
            return Err(ControlError::Unsupported("the fake cannot record".into()));
        }
        self.state.borrow_mut().recordings += 1;
        record_frames(self, target, due, stop)
    }

    fn perform(&mut self, action: &Action) -> Result<(), ControlError> {
        let mut s = self.state.borrow_mut();
        if let Action::MouseMove { .. } = action
            && let Some(window) = s.pop_up.take()
        {
            s.windows.insert(0, window);
        }
        s.actions.push(action.clone());
        s.kept = None;
        if matches!(action, Action::Click { .. })
            && let Some(delay) = s.change_after_click.take()
        {
            s.changes_at = Some(Instant::now() + delay);
        }
        match action {
            Action::Click { x, y, .. } => {
                let hit = s
                    .windows
                    .iter()
                    .find(|w| w.info.bounds.contains(*x, *y))
                    .map(|w| (w.info.id, w.close_button().contains(*x, *y)));
                if let Some((id, close)) = hit {
                    Self::raise(&mut s, id);
                    if close {
                        let i = s.windows.iter().position(|w| w.info.id == id).unwrap_or(0);
                        let w = s.windows.remove(i);
                        s.closed.push((id, w.text));
                        s.foreground = s.windows.first().map(|w| w.info.id);
                    }
                }
                Ok(())
            }
            Action::TypeText { text } => Self::type_into_front(&mut s, text),
            Action::Key { combo } => {
                let combo = parse_combo(combo).map_err(ControlError::Failed)?;
                let front = s.foreground;
                match (combo.modifiers.as_slice(), combo.key) {
                    ([], Key::Enter) => Self::type_into_front(&mut s, "\n"),
                    ([], Key::Backspace) | ([], Key::Delete) => {
                        let all = std::mem::take(&mut s.selected_all);
                        if let Some(w) = s.windows.iter_mut().find(|w| Some(w.info.id) == front) {
                            if all {
                                w.text.clear();
                            } else {
                                w.text.pop();
                            }
                        }
                        Ok(())
                    }
                    ([Key::Ctrl], Key::Char('a')) => {
                        s.selected_all = true;
                        Ok(())
                    }
                    _ => Ok(()),
                }
            }
            Action::MouseMove { .. } | Action::Drag { .. } | Action::Scroll { .. } => Ok(()),
        }
    }

    /// A frame as large as the last capture gives every line the window draws. A part of
    /// one gives the lines painted in it, and a line it cuts through loses what is cut.
    fn read_text(&mut self, frame: &Frame) -> Result<Vec<crate::TextLine>, ControlError> {
        let mut s = self.state.borrow_mut();
        s.text_reads.push((frame.width, frame.height));
        let Some(w) = s
            .last_captured
            .and_then(|id| s.windows.iter().find(|w| w.info.id == id))
        else {
            return Ok(Vec::new());
        };
        if (frame.width, frame.height) == s.last_size {
            let origin = w.info.bounds;
            return Ok(w
                .drawn
                .iter()
                .map(|line| crate::TextLine {
                    text: line.text.clone(),
                    bounds: Rect::new(
                        line.bounds.x - origin.x,
                        line.bounds.y - origin.y,
                        line.bounds.width,
                        line.bounds.height,
                    ),
                })
                .collect());
        }
        let inks: Vec<[u8; 4]> = w
            .drawn
            .iter()
            .enumerate()
            .map(|(i, line)| Self::ink(w.info.id, i, &line.text))
            .collect();
        let mut found = vec![None::<Rect>; inks.len()];
        for (at, px) in frame.rgba.as_chunks::<4>().0.iter().enumerate() {
            if let Some(i) = inks.iter().position(|ink| ink == px) {
                let (x, y) = (at as u32 % frame.width, at as u32 / frame.width);
                let dot = Rect::new(x as i32, y as i32, 1, 1);
                found[i] = Some(found[i].map_or(dot, |r| r.union(&dot)));
            }
        }
        Ok(w.drawn
            .iter()
            .zip(found)
            .filter_map(|(line, shown)| {
                let bounds = shown?;
                let size = |r: Rect| r.width as usize * r.height as usize;
                let chars = line.text.chars().count() * size(bounds) / size(line.bounds).max(1);
                let text: String = line.text.chars().take(chars).collect();
                (!text.is_empty()).then_some(crate::TextLine { text, bounds })
            })
            .collect())
    }

    fn ui_tree(&mut self, window: u64, _limits: TreeLimits) -> Result<UiNode, ControlError> {
        self.state.borrow_mut().tree_reads += 1;
        let s = self.state.borrow();
        std::thread::sleep(s.tree_takes);
        let w = s
            .windows
            .iter()
            .find(|w| w.info.id == window)
            .ok_or_else(|| ControlError::NotFound(format!("window {window}")))?;
        if !w.drawn.is_empty() {
            return Ok(UiNode {
                role: "window".into(),
                name: w.info.title.clone(),
                bounds: Some(w.info.bounds),
                enabled: true,
                focused: s.foreground == Some(window),
                ..UiNode::default()
            });
        }
        Ok(UiNode {
            role: "window".into(),
            name: w.info.title.clone(),
            bounds: Some(w.info.bounds),
            enabled: true,
            focused: s.foreground == Some(window),
            children: [
                UiNode {
                    role: "edit".into(),
                    name: "Text".into(),
                    automation_id: "input".into(),
                    bounds: Some(w.field()),
                    enabled: true,
                    value: Some(w.text.clone()),
                    ..UiNode::default()
                },
                UiNode {
                    role: "button".into(),
                    name: "Done".into(),
                    automation_id: "done".into(),
                    bounds: Some(w.close_button()),
                    enabled: true,
                    ..UiNode::default()
                },
            ]
            .into_iter()
            .chain(w.more.iter().cloned())
            .collect(),
            ..UiNode::default()
        })
    }

    fn ui_tree_within(
        &mut self,
        window: u64,
        limits: TreeLimits,
        time: Duration,
    ) -> Result<UiNode, ControlError> {
        let s = self.state.borrow();
        if !s.trees_stop_in_time || s.tree_takes <= time {
            drop(s);
            return self.ui_tree(window, limits);
        }
        drop(s);
        let mut s = self.state.borrow_mut();
        s.tree_reads += 1;
        std::thread::sleep(time);
        let w = s
            .windows
            .iter()
            .find(|w| w.info.id == window)
            .ok_or_else(|| ControlError::NotFound(format!("window {window}")))?;
        Ok(UiNode {
            role: "window".into(),
            name: w.info.title.clone(),
            bounds: Some(w.info.bounds),
            enabled: true,
            truncated: true,
            ..UiNode::default()
        })
    }

    fn close_window(&mut self, window: u64) -> Result<(), ControlError> {
        let mut s = self.state.borrow_mut();
        let i = s
            .windows
            .iter()
            .position(|w| w.info.id == window)
            .ok_or_else(|| ControlError::NotFound(format!("window {window}")))?;
        let w = s.windows.remove(i);
        s.closed.push((window, w.text));
        if s.foreground == Some(window) {
            s.foreground = s.windows.first().map(|w| w.info.id);
        }
        Ok(())
    }

    fn launch_program(
        &mut self,
        program: &std::path::Path,
        args: &[String],
    ) -> Result<u32, ControlError> {
        let mut s = self.state.borrow_mut();
        if s.launches.is_empty() {
            return Err(ControlError::Unsupported(
                "this fake desktop is this machine".into(),
            ));
        }
        let window = s.launches.remove(0);
        let (id, pid) = (window.info.id, window.info.process_id);
        s.launched.push((program.to_path_buf(), args.to_vec()));
        s.windows.insert(0, window);
        s.foreground = Some(id);
        Ok(pid)
    }

    fn approve_launched(&mut self, window: u64) -> Result<(), ControlError> {
        self.state.borrow_mut().launch_approvals.push(window);
        Ok(())
    }

    fn installed_target(&self) -> Option<crate::InstalledTarget> {
        self.state.borrow().installed.clone()
    }

    fn launch_installed(&mut self, path: &str, args: &[String]) -> Result<u32, ControlError> {
        let covered = self
            .state
            .borrow()
            .installed
            .as_ref()
            .is_some_and(|t| t.covers(path));
        if !covered {
            return Err(ControlError::Refused(format!(
                "{path} is not the installed target"
            )));
        }
        self.launch_program(std::path::Path::new(path), args)
    }

    fn end_program(&mut self, pid: u32) -> Result<(), ControlError> {
        let mut s = self.state.borrow_mut();
        if !s.launched.is_empty() {
            s.ended.push(pid);
            let gone: Vec<u64> = s
                .windows
                .iter()
                .filter(|w| w.info.process_id == pid)
                .map(|w| w.info.id)
                .collect();
            s.windows.retain(|w| w.info.process_id != pid);
            if s.foreground.is_some_and(|f| gone.contains(&f)) {
                s.foreground = s.windows.first().map(|w| w.info.id);
            }
            return Ok(());
        }
        Err(ControlError::Unsupported(
            "this fake desktop started no programs".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MouseButton;

    #[test]
    fn the_fake_types_draws_and_closes() {
        let mut d = FakeDesktop::new(vec![FakeWindow::new(
            1,
            "Helper",
            Rect::new(100, 100, 400, 300),
        )]);
        let before = d.capture(&CaptureTarget::Window(1)).unwrap();
        assert_eq!(before.area, Rect::new(100, 100, 400, 300));
        assert_eq!((before.frame.width, before.frame.height), (400, 300));
        d.perform(&Action::TypeText {
            text: "hi there".into(),
        })
        .unwrap();
        d.perform(&Action::Key {
            combo: "backspace".into(),
        })
        .unwrap();
        assert_eq!(d.text_of(1), "hi ther");
        let after = d.capture(&CaptureTarget::Window(1)).unwrap();
        assert_ne!(before.frame.screen_hash(), after.frame.screen_hash());
        let tree = d.ui_tree(1, TreeLimits::default()).unwrap();
        assert_eq!(tree.children[0].value.as_deref(), Some("hi ther"));
        let (x, y) = FakeWindow::new(1, "", Rect::new(100, 100, 400, 300))
            .close_button()
            .center();
        d.perform(&Action::Click {
            x,
            y,
            button: MouseButton::Left,
            count: 1,
        })
        .unwrap();
        assert_eq!(d.closed(), vec![(1, "hi ther".to_string())]);
        assert!(d.windows().unwrap().is_empty());
    }
}
