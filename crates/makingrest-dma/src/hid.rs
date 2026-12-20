//! HID output for the capture-card fallback. The default is a tiny line protocol over a
//! serial port (9600 8N1) read by an Arduino HID sketch; tests use an in-memory sink.

use makingrest_control::MouseButton;
use makingrest_wbcore::{TypedFailure, WbResult};
use std::io::Write;
use std::sync::{Arc, Mutex};

/// Where mouse and keyboard actions go when no agent is present.
pub trait HidSink: Send {
    fn mouse_move(&mut self, x: i32, y: i32) -> WbResult<()>;
    fn click(&mut self, x: i32, y: i32, button: MouseButton) -> WbResult<()>;
    fn drag(&mut self, from_x: i32, from_y: i32, to_x: i32, to_y: i32) -> WbResult<()>;
    fn key(&mut self, combo: &str) -> WbResult<()>;
    fn type_text(&mut self, text: &str) -> WbResult<()>;
    fn scroll(&mut self, x: i32, y: i32, dx: i32, dy: i32) -> WbResult<()>;
}

/// An in-memory sink recording every line that would be sent to the Arduino.
pub struct FakeHidSink {
    events: Arc<Mutex<Vec<String>>>,
    fail: bool,
}

impl FakeHidSink {
    pub fn new() -> (Self, Arc<Mutex<Vec<String>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                events: events.clone(),
                fail: false,
            },
            events,
        )
    }

    pub fn failing() -> Self {
        Self {
            events: Arc::new(Mutex::new(Vec::new())),
            fail: true,
        }
    }

    fn push(&self, line: String) -> WbResult<()> {
        if self.fail {
            return Err(TypedFailure::new(
                "HidWriteFailed",
                "the HID sink rejected the report",
                "check the Arduino is connected and its COM port is free",
            ));
        }
        self.events.lock().unwrap().push(line);
        Ok(())
    }
}

impl HidSink for FakeHidSink {
    fn mouse_move(&mut self, x: i32, y: i32) -> WbResult<()> {
        self.push(format!("M {x} {y}"))
    }
    fn click(&mut self, x: i32, y: i32, button: MouseButton) -> WbResult<()> {
        let code = match button {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 3,
        };
        self.push(format!("C {x} {y} {code}"))
    }
    fn drag(&mut self, from_x: i32, from_y: i32, to_x: i32, to_y: i32) -> WbResult<()> {
        self.push(format!("D {from_x} {from_y} {to_x} {to_y}"))
    }
    fn key(&mut self, combo: &str) -> WbResult<()> {
        self.push(format!("K {combo}"))
    }
    fn type_text(&mut self, text: &str) -> WbResult<()> {
        self.push(format!(
            "T {}",
            makingrest_wbcore::ids::hex(text.as_bytes())
        ))
    }
    fn scroll(&mut self, x: i32, y: i32, dx: i32, dy: i32) -> WbResult<()> {
        self.push(format!("S {x} {y} {dx} {dy}"))
    }
}

/// A serial (or file/pipe) HID sink. The Arduino sketch reads one line per report:
/// `M x y`, `C x y button`, `D x1 y1 x2 y2`, `K combo`, `T <hex utf8>`, `S x y dx dy`.
pub struct SerialHidSink {
    port: String,
    out: Mutex<Box<dyn Write + Send>>,
}

impl SerialHidSink {
    /// Opens `\\.\COMx` (or a test file path) for writing.
    pub fn open(port: &str) -> WbResult<Self> {
        let path = if port.starts_with(r"\\") || std::path::Path::new(port).is_absolute() {
            port.to_string()
        } else {
            format!(r"\\.\{port}")
        };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| {
                TypedFailure::new(
                    "HidDeviceMissing",
                    format!("could not open HID port {path}: {e}"),
                    "check the Arduino COM port name ([dma] hid_port) and that no serial monitor holds it",
                )
            })?;
        Ok(Self {
            port: path,
            out: Mutex::new(Box::new(file)),
        })
    }

    pub fn from_writer(port: impl Into<String>, writer: Box<dyn Write + Send>) -> Self {
        Self {
            port: port.into(),
            out: Mutex::new(writer),
        }
    }

    fn send(&self, line: &str) -> WbResult<()> {
        let mut out = self.out.lock().map_err(|_| {
            TypedFailure::new(
                "HidWriteFailed",
                "HID writer lock poisoned",
                "restart the helper",
            )
        })?;
        writeln!(out, "{line}").map_err(|e| {
            TypedFailure::new(
                "HidWriteFailed",
                format!("could not write to {}: {e}", self.port),
                "check the Arduino is connected and its COM port is free",
            )
        })?;
        out.flush().map_err(|e| {
            TypedFailure::new(
                "HidWriteFailed",
                format!("could not flush {}: {e}", self.port),
                "check the Arduino is connected",
            )
        })
    }
}

impl HidSink for SerialHidSink {
    fn mouse_move(&mut self, x: i32, y: i32) -> WbResult<()> {
        self.send(&format!("M {x} {y}"))
    }
    fn click(&mut self, x: i32, y: i32, button: MouseButton) -> WbResult<()> {
        let code = match button {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 3,
        };
        self.send(&format!("C {x} {y} {code}"))
    }
    fn drag(&mut self, from_x: i32, from_y: i32, to_x: i32, to_y: i32) -> WbResult<()> {
        self.send(&format!("D {from_x} {from_y} {to_x} {to_y}"))
    }
    fn key(&mut self, combo: &str) -> WbResult<()> {
        self.send(&format!("K {combo}"))
    }
    fn type_text(&mut self, text: &str) -> WbResult<()> {
        self.send(&format!(
            "T {}",
            makingrest_wbcore::ids::hex(text.as_bytes())
        ))
    }
    fn scroll(&mut self, x: i32, y: i32, dx: i32, dy: i32) -> WbResult<()> {
        self.send(&format!("S {x} {y} {dx} {dy}"))
    }
}
