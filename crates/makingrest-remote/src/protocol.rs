//! Wire messages. Every frame is JSON inside a small versioned header (see `framing`).

use makingrest_control::{Action, Monitor, Rect, TextLine, UiNode, WindowInfo};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Protocol version. Bumped only for an incompatible wire change.
pub const PROTOCOL: u32 = 1;
/// Default TCP port for the LAN listener.
pub const DEFAULT_PORT: u16 = 43655;
/// The agent's executable name in `payload\bin`.
pub const AGENT_EXE: &str = "makingrest-agent.exe";
/// Control pipe the uninstaller uses to stop the hidden background agent.
pub const CONTROL_PIPE: &str = "makingrest-agent-control";

/// First frame on every connection, from both roles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub version: String,
    /// `harness` or `agent`.
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default)]
    pub cert_fp: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// One request on a connection. `device_id` is required once paired.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(flatten)]
    pub op: Op,
}

/// One reply, correlated by request id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    pub ok: bool,
    #[serde(default)]
    pub result: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
}

impl Response {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            id,
            ok: true,
            result,
            error: None,
        }
    }

    pub fn err(id: u64, error: ErrorBody) -> Self {
        Self {
            id,
            ok: false,
            result: Value::Null,
            error: Some(error),
        }
    }

    pub fn into_result(self) -> Result<Value, ErrorBody> {
        if self.ok {
            Ok(self.result)
        } else {
            Err(self.error.unwrap_or(ErrorBody {
                code: "AgentError".into(),
                message: "the agent returned an error without details".into(),
                fix: "restart the agent and try again".into(),
            }))
        }
    }
}

/// Typed failure on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
    pub fix: String,
}

impl From<makingrest_wbcore::TypedFailure> for ErrorBody {
    fn from(e: makingrest_wbcore::TypedFailure) -> Self {
        Self {
            code: e.code,
            message: e.message,
            fix: e.fix,
        }
    }
}

impl ErrorBody {
    pub fn into_typed(self) -> makingrest_wbcore::TypedFailure {
        makingrest_wbcore::TypedFailure::new(self.code, self.message, self.fix)
    }
}

/// Example challenge reply for pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairChallenge {
    pub server_cert_fp: String,
    pub server_cert_der: String,
    pub server_nonce: String,
    pub device_id: String,
    pub endpoint: String,
    pub agent_version: String,
    pub protocol: u32,
}

/// Result of a pairing confirm/poll.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairStatus {
    pub paired: bool,
    pub pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_hint: Option<String>,
}

/// What to capture, in wire form (`CaptureTarget` is not Serialize).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireCaptureTarget {
    Desktop,
    Monitor { index: usize },
    Window { id: u64 },
    Region { rect: Rect },
}

impl From<&makingrest_control::CaptureTarget> for WireCaptureTarget {
    fn from(t: &makingrest_control::CaptureTarget) -> Self {
        match t {
            makingrest_control::CaptureTarget::Desktop => WireCaptureTarget::Desktop,
            makingrest_control::CaptureTarget::Monitor(i) => {
                WireCaptureTarget::Monitor { index: *i }
            }
            makingrest_control::CaptureTarget::Window(id) => WireCaptureTarget::Window { id: *id },
            makingrest_control::CaptureTarget::Region(r) => WireCaptureTarget::Region { rect: *r },
        }
    }
}

impl From<&WireCaptureTarget> for makingrest_control::CaptureTarget {
    fn from(t: &WireCaptureTarget) -> Self {
        match t {
            WireCaptureTarget::Desktop => makingrest_control::CaptureTarget::Desktop,
            WireCaptureTarget::Monitor { index } => {
                makingrest_control::CaptureTarget::Monitor(*index)
            }
            WireCaptureTarget::Window { id } => makingrest_control::CaptureTarget::Window(*id),
            WireCaptureTarget::Region { rect } => makingrest_control::CaptureTarget::Region(*rect),
        }
    }
}

/// A captured frame as PNG plus its desktop rectangle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireCapture {
    pub png: String,
    pub area: Rect,
    pub method: String,
}

/// The `Hello` capability of an agent that knows `Op::Record`.
pub const CAP_RECORD: &str = "record";
/// The most frames one `Op::Record` may ask for, and how late the last one may be due. The
/// agent serves nothing else while it records.
pub const MAX_RECORD_FRAMES: usize = 16;
pub const MAX_RECORD_MS: u64 = 10_000;

/// One frame of an `Op::Record` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTimedCapture {
    #[serde(flatten)]
    pub capture: WireCapture,
    /// When the agent really took it, counted from the start of the recording.
    pub at_ms: u64,
    /// The agent's windows, front to back, right after it, which tell the harness what to
    /// blank out.
    pub windows: Vec<WindowInfo>,
}

/// UI tree limits in wire form (control's TreeLimits is not Serialize).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTreeLimits {
    pub max_depth: usize,
    pub max_nodes: usize,
    pub max_value_chars: usize,
}

impl From<&makingrest_control::TreeLimits> for WireTreeLimits {
    fn from(l: &makingrest_control::TreeLimits) -> Self {
        Self {
            max_depth: l.max_depth,
            max_nodes: l.max_nodes,
            max_value_chars: l.max_value_chars,
        }
    }
}

impl From<&WireTreeLimits> for makingrest_control::TreeLimits {
    fn from(l: &WireTreeLimits) -> Self {
        Self {
            max_depth: l.max_depth,
            max_nodes: l.max_nodes,
            max_value_chars: l.max_value_chars,
        }
    }
}

/// One file to stage on the game machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSpec {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// The `Hello` capability of an agent that knows `Op::TargetFileInfo` and
/// `Op::ReadTargetFile`.
pub const CAP_READ_TARGET: &str = "read_target_file";
/// The largest game file the agent hashes or reads from.
pub const MAX_TARGET_FILE_BYTES: u64 = 1024 * 1024 * 1024;
/// The most bytes one `Op::ReadTargetFile` may ask for.
pub const MAX_READ_CHUNK: u32 = 4 * 1024 * 1024;

/// The reply to `Op::ReadTargetFile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetFileChunk {
    pub offset: u64,
    /// The bytes as base64. Fewer than asked for when the file ends first.
    pub data: String,
}

/// Every operation the agent understands. There is no memory operation by design.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Ping,
    PairBegin {
        client_cert_fp: String,
        client_nonce: String,
        client_cert_der: String,
    },
    PairConfirm {
        code: String,
    },
    PairPoll,
    Unpair,
    Monitors,
    Windows,
    WindowAt {
        x: i32,
        y: i32,
    },
    WindowAtInput {
        x: i32,
        y: i32,
    },
    WindowPassesInput {
        window: u64,
    },
    Foreground,
    Focus {
        window: u64,
    },
    Capture {
        target: WireCaptureTarget,
    },
    /// Captures `target` anew at each of the `due_ms` times, counted from when the agent
    /// starts on it, and replies with all the frames in that order.
    Record {
        target: WireCaptureTarget,
        due_ms: Vec<u64>,
    },
    Perform {
        action: Action,
    },
    UiTree {
        window: u64,
        limits: WireTreeLimits,
    },
    ReadText {
        png: String,
    },
    CloseWindow {
        window: u64,
    },
    Locked,
    Identify {
        duration_ms: u64,
    },
    ApproveWindow {
        window: u64,
    },
    ReleaseApproval,
    StageBegin {
        files: Vec<StageSpec>,
    },
    StageChunk {
        path: String,
        offset: u64,
        data: String,
    },
    StageCommit {
        path: String,
    },
    Launch {
        path: String,
        args: Vec<String>,
        workdir: Option<String>,
    },
    Kill {
        pid: u32,
    },
    /// Declares, for this connection, the installed program (`exe`) and/or game folder
    /// (`dir`) on the agent that `LaunchTarget` may start. The agent checks both against
    /// its own files and keeps the first declaration for the rest of the connection.
    SetTarget {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exe: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dir: Option<String>,
    },
    /// Starts an installed program in place: only the declared `exe`, or a program
    /// inside the declared `dir`.
    LaunchTarget {
        path: String,
        #[serde(default)]
        args: Vec<String>,
    },
    /// Size and hash of an .exe, .dll, or .dat file inside the declared `dir`, as a
    /// `StageSpec`. Needs both `exe` and `dir` declared, with the program in the folder.
    TargetFileInfo {
        path: String,
    },
    /// Up to `len` bytes at `offset` of a file `TargetFileInfo` would describe, as a
    /// `TargetFileChunk`. The agent keeps no state between reads, so the harness compares
    /// the whole copy with the hash to notice a file that changed meanwhile.
    ReadTargetFile {
        path: String,
        offset: u64,
        len: u32,
    },
}

impl Op {
    pub fn name(&self) -> &'static str {
        match self {
            Op::Ping => "ping",
            Op::PairBegin { .. } => "pair_begin",
            Op::PairConfirm { .. } => "pair_confirm",
            Op::PairPoll => "pair_poll",
            Op::Unpair => "unpair",
            Op::Monitors => "monitors",
            Op::Windows => "windows",
            Op::WindowAt { .. } => "window_at",
            Op::WindowAtInput { .. } => "window_at_input",
            Op::WindowPassesInput { .. } => "window_passes_input",
            Op::Foreground => "foreground",
            Op::Focus { .. } => "focus",
            Op::Capture { .. } => "capture",
            Op::Record { .. } => "record",
            Op::Perform { .. } => "perform",
            Op::UiTree { .. } => "ui_tree",
            Op::ReadText { .. } => "read_text",
            Op::CloseWindow { .. } => "close_window",
            Op::Locked => "locked",
            Op::Identify { .. } => "identify",
            Op::ApproveWindow { .. } => "approve_window",
            Op::ReleaseApproval => "release_approval",
            Op::StageBegin { .. } => "stage_begin",
            Op::StageChunk { .. } => "stage_chunk",
            Op::StageCommit { .. } => "stage_commit",
            Op::Launch { .. } => "launch",
            Op::Kill { .. } => "kill",
            Op::SetTarget { .. } => "set_target",
            Op::LaunchTarget { .. } => "launch_target",
            Op::TargetFileInfo { .. } => "target_file_info",
            Op::ReadTargetFile { .. } => "read_target_file",
        }
    }

    /// Operations allowed before pairing (besides Hello).
    pub fn allowed_unpaired(&self) -> bool {
        matches!(
            self,
            Op::Ping | Op::PairBegin { .. } | Op::PairConfirm { .. } | Op::PairPoll
        )
    }

    /// Operations that can change the game side; never auto-retried after send, and
    /// input/focus/close/launch/kill require an approved window.
    pub fn is_mutating(&self) -> bool {
        matches!(
            self,
            Op::Focus { .. }
                | Op::Perform { .. }
                | Op::CloseWindow { .. }
                | Op::Identify { .. }
                | Op::StageBegin { .. }
                | Op::StageChunk { .. }
                | Op::StageCommit { .. }
                | Op::Launch { .. }
                | Op::Kill { .. }
                | Op::SetTarget { .. }
                | Op::LaunchTarget { .. }
                | Op::ApproveWindow { .. }
                | Op::ReleaseApproval
                | Op::Unpair
        )
    }

    /// The window this operation targets, when it has one.
    pub fn window(&self) -> Option<u64> {
        match self {
            Op::Focus { window }
            | Op::CloseWindow { window }
            | Op::UiTree { window, .. }
            | Op::WindowPassesInput { window }
            | Op::ApproveWindow { window } => Some(*window),
            Op::Capture {
                target: WireCaptureTarget::Window { id },
            }
            | Op::Record {
                target: WireCaptureTarget::Window { id },
                ..
            } => Some(*id),
            _ => None,
        }
    }
}

/// Result shapes used by the client to deserialize replies without guessing.
pub fn monitors_value(monitors: &[Monitor]) -> Value {
    json!(monitors)
}

pub fn windows_value(windows: &[WindowInfo]) -> Value {
    json!(windows)
}

pub fn ui_node_value(node: &UiNode) -> Value {
    json!(node)
}

pub fn text_lines_value(lines: &[TextLine]) -> Value {
    json!(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_read_ops_round_trip_and_are_not_mutating() {
        let path = r"C:\Games\Game\game.exe";
        let cases = [
            (
                Op::TargetFileInfo { path: path.into() },
                json!({"id": 3, "op": "target_file_info", "path": path}),
            ),
            (
                Op::ReadTargetFile {
                    path: path.into(),
                    offset: MAX_TARGET_FILE_BYTES,
                    len: MAX_READ_CHUNK,
                },
                json!({
                    "id": 3, "op": "read_target_file", "path": path,
                    "offset": MAX_TARGET_FILE_BYTES, "len": MAX_READ_CHUNK,
                }),
            ),
        ];
        for (op, wire) in cases {
            assert_eq!(wire["op"], op.name());
            assert!(!op.is_mutating());
            assert!(!op.allowed_unpaired());
            assert_eq!(op.window(), None);
            let request = Request {
                id: 3,
                device_id: None,
                op,
            };
            assert_eq!(serde_json::to_value(&request).unwrap(), wire);
            assert_eq!(serde_json::from_value::<Request>(wire).unwrap(), request);
        }
    }
}
