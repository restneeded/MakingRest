//! `CaptureCardDesktop`: one synthetic window backed by a capture device, with mouse and
//! keyboard sent as HID reports. Used when the user refuses the LAN agent.

use crate::capture_card::CaptureSource;
use crate::hid::HidSink;
use makingrest_control::{
    Action, Capture, CaptureTarget, ControlError, Desktop, Frame, Monitor, MouseButton, Rect,
    TextLine, TreeLimits, UiNode, WindowInfo,
};
use makingrest_wbcore::TypedFailure;
use std::time::Duration;

/// Synthetic window id for the captured game.
pub const GAME_WINDOW: u64 = 1;

/// Typed failure when a launch is requested without an agent.
pub fn launch_unsupported() -> TypedFailure {
    TypedFailure::new(
        "LaunchUnsupported",
        "the capture-card backend cannot launch the game",
        "the game must be started by hand on the capture machine",
    )
}

pub struct CaptureCardDesktop {
    source: Box<dyn CaptureSource>,
    hid: Option<Box<dyn HidSink>>,
    width: u32,
    height: u32,
    card: String,
}

impl CaptureCardDesktop {
    pub fn new(
        source: Box<dyn CaptureSource>,
        hid: Option<Box<dyn HidSink>>,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            source,
            hid,
            width,
            height,
            card: "capture-card".into(),
        }
    }

    pub fn with_card_name(mut self, name: impl Into<String>) -> Self {
        self.card = name.into();
        self
    }

    fn area(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    fn hid(&mut self) -> Result<&mut (dyn HidSink + 'static), ControlError> {
        self.hid.as_deref_mut().ok_or_else(|| {
            ControlError::Unsupported(
                "no HID device is configured; set [dma] hid_port or connect the Arduino".into(),
            )
        })
    }

    fn hid_error(e: TypedFailure) -> ControlError {
        ControlError::Failed(format!("{} (fix: {})", e.message, e.fix))
    }
}

impl Desktop for CaptureCardDesktop {
    fn backend(&self) -> &str {
        "capture_card"
    }

    fn monitors(&mut self) -> Result<Vec<Monitor>, ControlError> {
        let area = self.area();
        Ok(vec![Monitor {
            index: 0,
            name: "Capture Card".into(),
            friendly_name: self.card.clone(),
            id: "capture-card-0".into(),
            bounds: area,
            work_area: area,
            scale: 1.0,
            primary: true,
        }])
    }

    fn windows(&mut self) -> Result<Vec<WindowInfo>, ControlError> {
        Ok(vec![WindowInfo {
            id: GAME_WINDOW,
            title: "Captured Game".into(),
            process_id: 0,
            process_name: "capture-card".into(),
            bounds: self.area(),
            minimized: false,
            foreground: true,
            owner: None,
        }])
    }

    fn window_at(&mut self, x: i32, y: i32) -> Result<Option<u64>, ControlError> {
        Ok(self.area().contains(x, y).then_some(GAME_WINDOW))
    }

    fn window_at_input(&mut self, x: i32, y: i32) -> Result<Option<u64>, ControlError> {
        self.window_at(x, y)
    }

    fn foreground(&mut self) -> Result<Option<u64>, ControlError> {
        Ok(Some(GAME_WINDOW))
    }

    fn focus(&mut self, window: u64) -> Result<(), ControlError> {
        if window == GAME_WINDOW {
            Ok(())
        } else {
            Err(ControlError::NotFound(format!(
                "no capture window {window}"
            )))
        }
    }

    fn capture(&mut self, target: &CaptureTarget) -> Result<Capture, ControlError> {
        let frame = self.source.grab(Duration::from_secs(2)).map_err(|e| {
            ControlError::Failed(format!("{}: {} (fix: {})", e.code, e.message, e.fix))
        })?;
        if frame.width != self.width || frame.height != self.height {
            return Err(ControlError::Failed(format!(
                "capture frame is {}x{}, expected {}x{}; update [dma] capture size",
                frame.width, frame.height, self.width, self.height
            )));
        }
        if is_black(&frame) {
            return Err(ControlError::Failed(
                "CaptureBlackOrExclusive: the capture card returned a black frame; the game may be in exclusive fullscreen — use borderless/windowed or a capture card (fix: switch the game to borderless or windowed, then retry)".into(),
            ));
        }
        let area = match target {
            CaptureTarget::Desktop
            | CaptureTarget::Monitor(0)
            | CaptureTarget::Window(GAME_WINDOW) => self.area(),
            CaptureTarget::Monitor(n) => {
                return Err(ControlError::NotFound(format!("no capture monitor {n}")));
            }
            CaptureTarget::Window(id) => {
                return Err(ControlError::NotFound(format!("no capture window {id}")));
            }
            CaptureTarget::Region(r) => r
                .intersect(&self.area())
                .ok_or_else(|| ControlError::Failed("the capture region is off screen".into()))?,
        };
        let frame = if area == self.area() {
            frame
        } else {
            frame
                .crop(area)
                .map_err(|e| ControlError::Failed(format!("could not crop the capture: {e}")))?
        };
        Ok(Capture {
            frame,
            area,
            method: "capture_card".into(),
        })
    }

    fn perform(&mut self, action: &Action) -> Result<(), ControlError> {
        match action {
            Action::MouseMove { x, y } => self.hid()?.mouse_move(*x, *y).map_err(Self::hid_error),
            Action::Click {
                x,
                y,
                button,
                count,
            } => {
                let count = (*count).max(1);
                for _ in 0..count {
                    self.hid()?
                        .click(*x, *y, *button)
                        .map_err(Self::hid_error)?;
                }
                Ok(())
            }
            Action::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
            } => self
                .hid()?
                .drag(*from_x, *from_y, *to_x, *to_y)
                .map_err(Self::hid_error),
            Action::TypeText { text } => self.hid()?.type_text(text).map_err(Self::hid_error),
            Action::Key { combo } => self.hid()?.key(combo).map_err(Self::hid_error),
            Action::Scroll { x, y, dx, dy } => self
                .hid()?
                .scroll(*x, *y, *dx, *dy)
                .map_err(Self::hid_error),
        }
    }

    fn ui_tree(&mut self, _window: u64, _limits: TreeLimits) -> Result<UiNode, ControlError> {
        Err(ControlError::Unsupported(
            "the capture-card desktop has no accessibility tree; use OCR on a captured frame"
                .into(),
        ))
    }

    fn read_text(&mut self, _frame: &Frame) -> Result<Vec<TextLine>, ControlError> {
        Err(ControlError::Unsupported(
            "OCR is not wired into the capture-card desktop; use the paired agent or a local OCR helper"
                .into(),
        ))
    }

    fn close_window(&mut self, _window: u64) -> Result<(), ControlError> {
        Err(ControlError::Unsupported(
            "closing the captured game is unsupported; use the paired agent or close it on the capture machine".into(),
        ))
    }

    fn locked(&mut self) -> bool {
        false
    }

    fn identify(&mut self, _duration: Duration) -> Result<(), ControlError> {
        Err(ControlError::Unsupported(
            "display identification is unsupported in capture-card mode".into(),
        ))
    }
}

fn is_black(frame: &Frame) -> bool {
    if frame.rgba.is_empty() {
        return true;
    }
    frame
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[0] <= 2 && p[1] <= 2 && p[2] <= 2)
}

/// Re-exported for callers that map mouse buttons to HID codes.
pub fn mouse_button_code(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 3,
    }
}
