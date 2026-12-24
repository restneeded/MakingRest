//! Capture-card frame source and device enumeration.

use makingrest_perception::Frame;
use makingrest_wbcore::{TypedFailure, WbResult};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Where the fallback backend grabs frames.
pub trait CaptureSource: Send {
    fn name(&self) -> String;
    fn grab(&mut self, timeout: Duration) -> WbResult<Frame>;
}

/// A scripted source for tests: plays the given frames in order, repeating the last.
pub struct FakeCaptureSource {
    frames: Vec<Frame>,
    next: usize,
    calls: Arc<Mutex<usize>>,
}

impl FakeCaptureSource {
    pub fn new(frames: Vec<Frame>) -> Self {
        Self {
            frames,
            next: 0,
            calls: Arc::new(Mutex::new(0)),
        }
    }

    pub fn calls(&self) -> Arc<Mutex<usize>> {
        self.calls.clone()
    }
}

impl CaptureSource for FakeCaptureSource {
    fn name(&self) -> String {
        "fake capture card".into()
    }

    fn grab(&mut self, _timeout: Duration) -> WbResult<Frame> {
        *self.calls.lock().unwrap() += 1;
        if self.frames.is_empty() {
            return Err(TypedFailure::new(
                "CaptureFrameTimeout",
                "the capture source produced no frame",
                "check the capture card is connected and its driver is installed",
            ));
        }
        let frame = self.frames[self.next.min(self.frames.len() - 1)].clone();
        self.next += 1;
        Ok(frame)
    }
}

/// A configured capture-card name, if any.
pub fn configured_capture_card() -> Option<String> {
    std::env::var("MAKINGREST_CAPTURE_CARD")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Validates that a capture card can be opened by name. Hardware capture-card access is
/// not implemented yet, so a configured name is not mistaken for a successful probe.
pub fn probe_capture_card(name: Option<&str>) -> WbResult<String> {
    match name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => Err(TypedFailure::unsupported(
            format!("capture-card hardware probing is not implemented for `{name}`"),
            "use the paired agent, or provide a synthetic CaptureSource in tests",
        )),
        None => Err(TypedFailure::new(
            "CaptureCardMissing",
            "no capture card is configured",
            "set [dma] capture_device or MAKINGREST_CAPTURE_CARD, or install the paired agent",
        )),
    }
}
