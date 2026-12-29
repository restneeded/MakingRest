//! Harness-side client: one-shot pairing, version probing, and `RemoteDesktop`, which
//! implements the existing `Desktop` trait over the paired LAN agent.

use crate::crypto::{TlsIdentity, random_nonce};
use crate::framing::{self, KIND_HELLO, KIND_REQUEST, KIND_RESPONSE};
use crate::pin_store::{self, HarnessPairing};
use crate::protocol::*;
use crate::sas::code as sas_code;
use crate::transport::{self, PeerCert, TlsStream};
use base64::Engine;
use makingrest_control::{
    Action, Capture, CaptureTarget, ControlError, Desktop, Frame, InstalledTarget, Monitor,
    StopSignal, TextLine, TimedCapture, TreeLimits, UiNode, WindowInfo,
};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Appends the default port when the endpoint has none.
pub fn normalize_endpoint(text: &str) -> String {
    let t = text
        .trim()
        .trim_start_matches("tls://")
        .trim_end_matches('/');
    if t.is_empty() {
        return String::new();
    }
    if let Some((_, port)) = t.rsplit_once(':')
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
    {
        return t.to_string();
    }
    format!("{t}:{DEFAULT_PORT}")
}

fn timeout_for(op: &Op) -> Duration {
    match op {
        Op::Capture { .. } => Duration::from_secs(15),
        // The recording itself, and then several captures' worth of encoding and sending.
        Op::Record { due_ms, .. } => {
            Duration::from_secs(30) + Duration::from_millis(due_ms.last().copied().unwrap_or(0))
        }
        Op::UiTree { .. } | Op::ReadText { .. } => Duration::from_secs(20),
        Op::Launch { .. }
        | Op::LaunchTarget { .. }
        | Op::StageBegin { .. }
        | Op::StageChunk { .. }
        | Op::StageCommit { .. }
        | Op::TargetFileInfo { .. }
        | Op::ReadTargetFile { .. } => Duration::from_secs(60),
        Op::Ping => Duration::from_secs(3),
        Op::Focus { .. }
        | Op::Perform { .. }
        | Op::CloseWindow { .. }
        | Op::ApproveWindow { .. }
        | Op::ReleaseApproval
        | Op::Identify { .. }
        | Op::Kill { .. } => Duration::from_secs(5),
        _ => Duration::from_secs(10),
    }
}

fn io_timeout_error(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    )
}

/// How long a connection stays open after its last reply. The agent serves one connection
/// at a time and hangs up on one that is quiet for a minute, so a run that keeps its
/// desktop open between tool calls must let go: `makingrest-wb launch --remote` and the
/// like need their turn, and an action that is never sent twice must not be the one to
/// find that the agent hung up. It is well under the time a connection waits for its turn.
const IDLE_CLOSE: Duration = Duration::from_millis(750);

/// How often a request that can be stopped looks at the stop switch while it waits.
const STOP_POLL: Duration = Duration::from_millis(20);

struct Conn {
    stream: TlsStream,
    hello: Hello,
    /// When the last reply arrived.
    used: Instant,
}

/// Closes the connection in `conn` once it has been idle for `IDLE_CLOSE`. The next
/// request opens a new one. Ends when the `RemoteDesktop` that owns `conn` is gone.
fn close_when_idle(conn: &Arc<Mutex<Option<Conn>>>) {
    let conn = Arc::downgrade(conn);
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(IDLE_CLOSE / 3);
            let Some(conn) = conn.upgrade() else {
                return;
            };
            // A lock that is held is a request under way, which is not idle.
            if let Ok(mut open) = conn.try_lock()
                && open
                    .as_ref()
                    .is_some_and(|c| c.used.elapsed() >= IDLE_CLOSE)
            {
                *open = None;
            }
        }
    });
}

/// A `Desktop` backed by the paired LAN agent. No tool schema changes.
pub struct RemoteDesktop {
    endpoint: String,
    pairing: HarnessPairing,
    identity: TlsIdentity,
    next_id: AtomicU64,
    /// Open while it is in use; see `close_when_idle`.
    conn: Arc<Mutex<Option<Conn>>>,
    /// The installed program or game folder this session declared, sent again on every
    /// new connection because the agent keeps it per connection.
    target: Option<InstalledTarget>,
    /// Whether the agent said it can start installed programs.
    supports_target: bool,
    /// Whether the agent said it can record several timed frames in one request.
    supports_record: bool,
    /// Whether the agent said it can read the declared game's files.
    supports_read_target: bool,
}

impl RemoteDesktop {
    /// Opens a connection to the paired agent and verifies the handshake.
    pub fn connect(endpoint: &str, pairing: HarnessPairing) -> WbResult<Self> {
        let endpoint = normalize_endpoint(endpoint);
        let identity = pairing.client_identity()?;
        let conn = open_connection(&endpoint, &identity, &pairing)?;
        let supports = |what: &str| conn.hello.capabilities.iter().any(|x| x == what);
        let supports_target = supports("launch_target");
        let supports_record = supports(CAP_RECORD);
        let supports_read_target = supports(CAP_READ_TARGET);
        let conn = Arc::new(Mutex::new(Some(conn)));
        close_when_idle(&conn);
        Ok(Self {
            endpoint,
            pairing,
            identity,
            next_id: AtomicU64::new(1),
            conn,
            supports_target,
            supports_record,
            supports_read_target,
            target: None,
        })
    }

    /// Declares the session's installed target on the agent: the program it may start in
    /// place and/or the game folder whose programs it may start. The agent checks both
    /// against its own files and refuses a missing program, a network path, or a folder
    /// as broad as a drive or the Windows folder. With neither set this does nothing.
    pub fn with_target(mut self, exe: Option<&str>, dir: Option<&str>) -> WbResult<Self> {
        let clean = |s: Option<&str>| s.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        let target = InstalledTarget {
            exe: clean(exe),
            dir: clean(dir),
        };
        if target.exe.is_none() && target.dir.is_none() {
            return Ok(self);
        }
        if !self.supports_target {
            return Err(TypedFailure::new(
                "AgentTooOld",
                "the paired agent cannot start installed programs",
                "update makingrest-agent on the game machine",
            ));
        }
        self.request(Op::SetTarget {
            exe: target.exe.clone(),
            dir: target.dir.clone(),
        })?;
        self.target = Some(target);
        Ok(self)
    }

    /// Starts the declared installed program, or a program in the declared game folder,
    /// in place on the agent and returns its pid there.
    pub fn launch_target(&self, path: &str, args: &[String]) -> WbResult<u32> {
        let result = self.request(Op::LaunchTarget {
            path: path.to_string(),
            args: args.to_vec(),
        })?;
        result
            .get("pid")
            .and_then(Value::as_u64)
            .map(|p| p as u32)
            .ok_or_else(|| {
                TypedFailure::new(
                    "AgentBadResult",
                    "launch_target reply had no pid",
                    "update the agent to match the harness",
                )
            })
    }

    /// Sends the declared target on a fresh connection, before anything else uses it.
    fn declare_target(&self, conn: &mut Conn) -> WbResult<()> {
        let Some(target) = &self.target else {
            return Ok(());
        };
        let op = Op::SetTarget {
            exe: target.exe.clone(),
            dir: target.dir.clone(),
        };
        conn.stream.set_read_timeout(Some(timeout_for(&op)));
        conn.stream.set_write_timeout(Some(timeout_for(&op)));
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let req = Request {
            id,
            device_id: Some(self.pairing.device_id.clone()),
            op,
        };
        let failed = |e: String| {
            TypedFailure::new(
                "AgentConnectionFailed",
                format!("could not declare the installed target after reconnecting: {e}"),
                "check the agent is running and the network is up",
            )
        };
        framing::write_json(&mut conn.stream, KIND_REQUEST, &req)
            .map_err(|e| failed(e.to_string()))?;
        let response: Response = framing::read_json(&mut conn.stream, Some(KIND_RESPONSE))
            .map_err(|e| failed(e.to_string()))?;
        if response.id != id {
            return Err(failed(format!(
                "the agent replied to request {} instead of {id}",
                response.id
            )));
        }
        response
            .into_result()
            .map(|_| ())
            .map_err(ErrorBody::into_typed)
    }

    /// Connects using the stored pairing (or the one for `endpoint`).
    pub fn connect_stored(endpoint: Option<&str>) -> WbResult<Self> {
        let pairing = load_pairing(endpoint)?.ok_or_else(|| {
            TypedFailure::new(
                "AgentUnpaired",
                "no paired agent is stored on this harness",
                "pair with `makingrest-wb agent pair --endpoint <host:port>` first",
            )
        })?;
        let ep = endpoint
            .map(normalize_endpoint)
            .unwrap_or_else(|| pairing.endpoint.clone());
        Self::connect(&ep, pairing)
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn pairing(&self) -> &HarnessPairing {
        &self.pairing
    }

    /// Sends one request. Read-only ops reconnect and retry once; mutating ops report
    /// `DeliveredUnknown` after a send failure so the caller can check the game state.
    pub fn request(&self, op: Op) -> WbResult<Value> {
        self.request_until(op, None)
    }

    /// `request`, which gives up with `Stopped` once `stop` is set while the agent is
    /// still at work. That hangs up on the agent, since its reply would come later.
    fn request_until(&self, op: Op, stop: Option<&StopSignal>) -> WbResult<Value> {
        let read_only = !op.is_mutating();
        let timeout = timeout_for(&op);
        let mut attempt = 0;
        loop {
            let mut guard = self.conn.lock().map_err(|_| {
                TypedFailure::new(
                    "AgentConnectionPoisoned",
                    "the remote connection lock was poisoned",
                    "reconnect to the agent",
                )
            })?;
            if guard.is_none() {
                let mut conn = open_connection(&self.endpoint, &self.identity, &self.pairing)?;
                self.declare_target(&mut conn)?;
                *guard = Some(conn)
            }
            let conn = guard.as_mut().expect("just connected");
            conn.stream.set_read_timeout(Some(timeout));
            conn.stream.set_write_timeout(Some(timeout));
            let id = self.next_id.fetch_add(1, Ordering::SeqCst);
            let req = Request {
                id,
                device_id: Some(self.pairing.device_id.clone()),
                op: op.clone(),
            };
            if let Err(e) = framing::write_json(&mut conn.stream, KIND_REQUEST, &req) {
                *guard = None;
                if !read_only || attempt >= 1 {
                    return Err(if op.is_mutating() {
                        TypedFailure::new(
                            "DeliveredUnknown",
                            format!(
                                "{} was sent but the connection failed before a reply ({e}); the action may have happened",
                                op.name()
                            ),
                            "check the game screen or state before retrying, then retry `makingrest-wb`",
                        )
                    } else {
                        TypedFailure::new(
                            "AgentConnectionFailed",
                            format!("could not send {} to the agent: {e}", op.name()),
                            "check the agent is running and the network is up",
                        )
                    });
                }
                attempt += 1;
                continue;
            }
            if let Some(stop) = stop {
                let sent = Instant::now();
                // A lost connection counts as readable, and the read below reports it.
                while sent.elapsed() < timeout
                    && !conn.stream.wait_readable(STOP_POLL).unwrap_or(true)
                {
                    if stop.is_stopped() {
                        *guard = None;
                        return Err(TypedFailure::new(
                            "Stopped",
                            format!("{} was stopped", op.name()),
                            "start again",
                        ));
                    }
                }
                conn.stream
                    .set_read_timeout(Some(timeout.saturating_sub(sent.elapsed()).max(STOP_POLL)));
            }
            let response: Response = match framing::read_json(&mut conn.stream, Some(KIND_RESPONSE))
            {
                Ok(response) => response,
                Err(e) => {
                    *guard = None;
                    let timed_out =
                        matches!(&e, framing::FrameError::Io(io) if io_timeout_error(io));
                    if !read_only || attempt >= 1 {
                        return Err(if op.is_mutating() {
                            TypedFailure::new(
                                "DeliveredUnknown",
                                format!(
                                    "{} was sent but no reply arrived ({}); the action may have happened",
                                    op.name(),
                                    if timed_out {
                                        "timed out"
                                    } else {
                                        "connection closed"
                                    }
                                ),
                                "check the game screen or state before retrying",
                            )
                        } else {
                            TypedFailure::new(
                                if timed_out {
                                    "Timeout"
                                } else {
                                    "AgentConnectionFailed"
                                },
                                format!("no reply to {} from the agent: {e}", op.name()),
                                "check the agent is running and the LAN connection",
                            )
                        });
                    }
                    attempt += 1;
                    continue;
                }
            };
            if response.id != id {
                *guard = None;
                return Err(TypedFailure::new(
                    "ResponseMismatch",
                    format!("agent replied to request {} instead of {id}", response.id),
                    "reconnect to the agent",
                ));
            }
            conn.used = Instant::now();
            return response.into_result().map_err(ErrorBody::into_typed);
        }
    }

    pub fn approve_window(&self, window: u64) -> WbResult<Value> {
        self.request(Op::ApproveWindow { window })
    }

    pub fn release_approval(&self) -> WbResult<Value> {
        self.request(Op::ReleaseApproval)
    }

    /// Stages files under the agent's staging folder. Paths are relative (for example
    /// `run-1/cheat.exe`). Returns the committed paths.
    pub fn stage_files(&self, files: &[(String, Vec<u8>)]) -> WbResult<Vec<String>> {
        let specs: Vec<StageSpec> = files
            .iter()
            .map(|(path, bytes)| StageSpec {
                path: path.clone(),
                size: bytes.len() as u64,
                sha256: sha256_hex(bytes),
            })
            .collect();
        self.request(Op::StageBegin { files: specs })?;
        for (path, bytes) in files {
            let mut offset = 0usize;
            if bytes.is_empty() {
                self.request(Op::StageChunk {
                    path: path.clone(),
                    offset: 0,
                    data: String::new(),
                })?;
            }
            while offset < bytes.len() {
                let end = (offset + 256 * 1024).min(bytes.len());
                let data = base64::engine::general_purpose::STANDARD.encode(&bytes[offset..end]);
                self.request(Op::StageChunk {
                    path: path.clone(),
                    offset: offset as u64,
                    data,
                })?;
                offset = end;
            }
            self.request(Op::StageCommit { path: path.clone() })?;
        }
        Ok(files.iter().map(|(p, _)| p.clone()).collect())
    }

    /// Copies `remote`, an .exe, .dll, or .dat file in the declared game folder, from the
    /// game machine to `dest`, and returns its resolved path there, size, and hash. A file
    /// larger than `max_bytes` is refused before anything is written. `dest` is replaced
    /// only once the whole copy matches the agent's hash; on a failure or `stop` it is left
    /// as it was. When `dest` already has the agent's hash, nothing is copied. Its folder must
    /// exist.
    pub fn fetch_target_file(
        &self,
        remote: &str,
        dest: &Path,
        max_bytes: u64,
        stop: &StopSignal,
    ) -> WbResult<StageSpec> {
        self.fetch_with(remote, dest, max_bytes, stop, &mut |_| {})
    }

    /// `fetch_target_file`, which calls `wrote` with the bytes copied so far after each
    /// chunk is written.
    fn fetch_with(
        &self,
        remote: &str,
        dest: &Path,
        max_bytes: u64,
        stop: &StopSignal,
        wrote: &mut dyn FnMut(u64),
    ) -> WbResult<StageSpec> {
        use sha2::{Digest, Sha256};
        if !self.supports_read_target {
            return Err(TypedFailure::new(
                "AgentTooOld",
                "the paired agent cannot read game files",
                "update makingrest-agent on the game machine",
            ));
        }
        let go_on = || {
            if stop.is_stopped() {
                return Err(TypedFailure::new(
                    "Stopped",
                    format!("copying `{remote}` was stopped"),
                    "start again",
                ));
            }
            Ok(())
        };
        let changed = || {
            TypedFailure::new(
                "TargetFileChanged",
                format!("`{remote}` changed while it was being copied"),
                "wait until no update of the game is running, then copy it again",
            )
        };
        let bad_reply = |why: String| {
            TypedFailure::new(
                "AgentBadResult",
                why,
                "update the agent to match the harness",
            )
        };

        go_on()?;
        let op = Op::TargetFileInfo {
            path: remote.to_string(),
        };
        let spec: StageSpec = parse_value(self.request_until(op, Some(stop))?)?;
        let limit = max_bytes.min(MAX_TARGET_FILE_BYTES);
        if spec.size > limit {
            return Err(TypedFailure::new(
                "TargetFileTooLarge",
                format!(
                    "`{remote}` is {} bytes, over the limit of {limit}",
                    spec.size
                ),
                "raise the copy limit, or copy the file to the harness PC by hand",
            ));
        }

        // An unchanged game library can be hundreds of megabytes, so it is not copied again.
        if std::fs::metadata(dest).is_ok_and(|m| m.is_file() && m.len() == spec.size)
            && makingrest_wbcore::BinaryId::of_file(dest)
                .is_ok_and(|id| id.0.eq_ignore_ascii_case(&spec.sha256))
        {
            return Ok(spec);
        }

        go_on()?;
        let mut part = PartFile::create(dest)?;
        let mut hasher = Sha256::new();
        let mut offset = 0u64;
        while offset < spec.size {
            go_on()?;
            let len = (spec.size - offset).min(u64::from(MAX_READ_CHUNK)) as u32;
            let op = Op::ReadTargetFile {
                path: remote.to_string(),
                offset,
                len,
            };
            let value = self.request_until(op, Some(stop)).map_err(|e| {
                // The range is inside the size the agent gave, so the file has shrunk.
                if e.code == "BadReadRange" {
                    changed()
                } else {
                    e
                }
            })?;
            let chunk: TargetFileChunk = parse_value(value)?;
            if chunk.offset != offset {
                return Err(bad_reply(format!(
                    "the agent sent offset {} of `{remote}` instead of {offset}",
                    chunk.offset
                )));
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&chunk.data)
                .map_err(|e| bad_reply(format!("the agent sent invalid base64: {e}")))?;
            if bytes.len() > len as usize {
                return Err(bad_reply(format!(
                    "the agent sent {} bytes of `{remote}` instead of {len}",
                    bytes.len()
                )));
            }
            if bytes.len() < len as usize {
                return Err(changed());
            }
            part.write(&bytes)?;
            hasher.update(&bytes);
            offset += u64::from(len);
            wrote(offset);
        }
        if !crate::crypto::hex(&hasher.finalize()).eq_ignore_ascii_case(&spec.sha256) {
            return Err(changed());
        }
        go_on()?;
        part.commit(dest, spec.size)?;
        Ok(spec)
    }

    /// Launches a staged file on the game machine. Only files this harness staged can be
    /// started; input to the program's windows still needs one of them approved.
    pub fn launch(&self, path: &str, args: &[String], workdir: Option<&str>) -> WbResult<u32> {
        let result = self.request(Op::Launch {
            path: path.to_string(),
            args: args.to_vec(),
            workdir: workdir.map(str::to_string),
        })?;
        result
            .get("pid")
            .and_then(Value::as_u64)
            .map(|p| p as u32)
            .ok_or_else(|| {
                TypedFailure::new(
                    "AgentBadResult",
                    "launch reply had no pid",
                    "update the agent to match the harness",
                )
            })
    }

    pub fn kill(&self, pid: u32) -> WbResult<()> {
        self.request(Op::Kill { pid })?;
        Ok(())
    }

    fn call<T: DeserializeOwned>(&self, op: Op) -> Result<T, ControlError> {
        let value = self.request(op).map_err(control_error)?;
        serde_json::from_value(value).map_err(|e| {
            ControlError::Failed(format!("the agent returned an unexpected result: {e}"))
        })
    }
}

/// A copy being written next to its destination. Dropping it before `commit` deletes it.
struct PartFile {
    path: PathBuf,
    /// Open until the copy is complete.
    file: Option<File>,
    committed: bool,
}

impl PartFile {
    /// Starts a new file, named so that it is never one another copy is writing.
    fn create(dest: &Path) -> WbResult<Self> {
        static COPIES: AtomicU64 = AtomicU64::new(0);
        let Some(name) = dest.file_name() else {
            return Err(copy_write_failed(dest, "it has no file name"));
        };
        let mut name = name.to_os_string();
        name.push(format!(
            ".{}-{}.part",
            std::process::id(),
            COPIES.fetch_add(1, Ordering::SeqCst)
        ));
        let path = dest.with_file_name(name);
        let file = File::create_new(&path).map_err(|e| copy_write_failed(&path, e))?;
        Ok(Self {
            path,
            file: Some(file),
            committed: false,
        })
    }

    fn write(&mut self, bytes: &[u8]) -> WbResult<()> {
        let mut file = self.file.as_ref().expect("open until commit");
        file.write_all(bytes)
            .map_err(|e| copy_write_failed(&self.path, e))
    }

    /// Checks that all `size` bytes are on the disk, and renames the file to `dest`.
    fn commit(mut self, dest: &Path, size: u64) -> WbResult<()> {
        let file = self.file.take().expect("open until commit");
        let written = file
            .sync_all()
            .and_then(|()| file.metadata())
            .map_err(|e| copy_write_failed(&self.path, e))?
            .len();
        // Windows does not rename a file that is open.
        drop(file);
        if written != size {
            return Err(copy_write_failed(
                &self.path,
                format!("it has {written} bytes instead of {size}"),
            ));
        }
        std::fs::rename(&self.path, dest).map_err(|e| copy_write_failed(dest, e))?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        // Closed first, since Windows does not delete a file that is open.
        self.file = None;
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn copy_write_failed(path: &Path, why: impl std::fmt::Display) -> TypedFailure {
    TypedFailure::new(
        "CopyWriteFailed",
        format!("could not write {}: {why}", path.display()),
        "check the folder exists on this PC, is writable, and has enough free space",
    )
}

fn decode_capture(wire: WireCapture) -> Result<Capture, ControlError> {
    let png = base64::engine::general_purpose::STANDARD
        .decode(&wire.png)
        .map_err(|e| ControlError::Failed(format!("agent capture base64 is invalid: {e}")))?;
    let frame = Frame::from_png(&png)
        .map_err(|e| ControlError::Failed(format!("agent capture PNG is unreadable: {e}")))?;
    Ok(Capture {
        frame,
        area: wire.area,
        method: wire.method,
    })
}

fn control_error(e: TypedFailure) -> ControlError {
    match e.code.as_str() {
        // Frames too large for one reply still fit one at a time, which is what a caller
        // does when recording is not supported.
        "Unsupported" | "RecordingTooLarge" => ControlError::Unsupported(e.message),
        "Stopped" => ControlError::Stopped,
        "Refused"
        | "ApprovalRequired"
        | "OutsideApprovedWindow"
        | "ApprovedWindowGone"
        | "OutsideTarget"
        | "TargetNotSet"
        | "BadTargetPath"
        | "TargetAlreadySet" => ControlError::Refused(format!("{} (fix: {})", e.message, e.fix)),
        "Timeout" | "DeliveredUnknown" => ControlError::Timeout(e.message),
        "NotFound" | "WindowNotFound" => ControlError::NotFound(e.message),
        "Gone" => ControlError::Gone(e.message),
        _ => ControlError::Failed(format!("{}: {} (fix: {})", e.code, e.message, e.fix)),
    }
}

impl Desktop for RemoteDesktop {
    fn backend(&self) -> &str {
        "remote"
    }

    fn monitors(&mut self) -> Result<Vec<Monitor>, ControlError> {
        self.call(Op::Monitors)
    }

    fn windows(&mut self) -> Result<Vec<WindowInfo>, ControlError> {
        self.call(Op::Windows)
    }

    fn window_at(&mut self, x: i32, y: i32) -> Result<Option<u64>, ControlError> {
        self.call(Op::WindowAt { x, y })
    }

    fn window_at_input(&mut self, x: i32, y: i32) -> Result<Option<u64>, ControlError> {
        self.call(Op::WindowAtInput { x, y })
    }

    fn window_passes_input(&mut self, window: u64) -> Result<bool, ControlError> {
        self.call(Op::WindowPassesInput { window })
    }

    fn foreground(&mut self) -> Result<Option<u64>, ControlError> {
        self.call(Op::Foreground)
    }

    fn focus(&mut self, window: u64) -> Result<(), ControlError> {
        self.request(Op::Focus { window })
            .map(|_| ())
            .map_err(control_error)
    }

    fn capture(&mut self, target: &CaptureTarget) -> Result<Capture, ControlError> {
        let wire: WireCapture = self.call(Op::Capture {
            target: WireCaptureTarget::from(target),
        })?;
        decode_capture(wire)
    }

    fn record(
        &mut self,
        target: &CaptureTarget,
        due: &[Duration],
        stop: &StopSignal,
    ) -> Result<Vec<TimedCapture>, ControlError> {
        if !self.supports_record {
            return Err(ControlError::Unsupported(
                "the paired agent cannot record timed frames. Update makingrest-agent on the game machine".into(),
            ));
        }
        let op = Op::Record {
            target: WireCaptureTarget::from(target),
            due_ms: due.iter().map(|d| d.as_millis() as u64).collect(),
        };
        let value = self.request_until(op, Some(stop)).map_err(control_error)?;
        let frames: Vec<WireTimedCapture> = serde_json::from_value(value).map_err(|e| {
            ControlError::Failed(format!("the agent returned an unexpected result: {e}"))
        })?;
        frames
            .into_iter()
            .map(|frame| {
                Ok(TimedCapture {
                    capture: decode_capture(frame.capture)?,
                    at: Duration::from_millis(frame.at_ms),
                    windows: frame.windows,
                })
            })
            .collect()
    }

    fn perform(&mut self, action: &Action) -> Result<(), ControlError> {
        self.request(Op::Perform {
            action: action.clone(),
        })
        .map(|_| ())
        .map_err(control_error)
    }

    fn ui_tree(&mut self, window: u64, limits: TreeLimits) -> Result<UiNode, ControlError> {
        self.call(Op::UiTree {
            window,
            limits: WireTreeLimits::from(&limits),
        })
    }

    fn read_text(&mut self, frame: &Frame) -> Result<Vec<TextLine>, ControlError> {
        let png = frame
            .to_png()
            .map_err(|e| ControlError::Failed(format!("could not encode frame: {e}")))?;
        let png = base64::engine::general_purpose::STANDARD.encode(png);
        self.call(Op::ReadText { png })
    }

    fn close_window(&mut self, window: u64) -> Result<(), ControlError> {
        self.request(Op::CloseWindow { window })
            .map(|_| ())
            .map_err(control_error)
    }

    fn locked(&mut self) -> bool {
        self.request(Op::Locked)
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    fn identify(&mut self, duration: Duration) -> Result<(), ControlError> {
        self.request(Op::Identify {
            duration_ms: duration.as_millis().min(u64::MAX as u128) as u64,
        })
        .map(|_| ())
        .map_err(control_error)
    }

    /// Copies the program to the agent's staging folder, in a folder of its own so a
    /// copy still running is never overwritten, and starts it there.
    fn launch_program(
        &mut self,
        program: &std::path::Path,
        args: &[String],
    ) -> Result<u32, ControlError> {
        let (dir, rel) = launch_paths(program)?;
        let bytes = std::fs::read(program).map_err(|e| {
            ControlError::Failed(format!("could not read {}: {e}", program.display()))
        })?;
        self.stage_files(&[(rel.clone(), bytes)])
            .map_err(control_error)?;
        self.launch(&rel, args, Some(&dir)).map_err(control_error)
    }

    fn approve_launched(&mut self, window: u64) -> Result<(), ControlError> {
        self.approve_window(window)
            .map(|_| ())
            .map_err(control_error)
    }

    fn end_program(&mut self, pid: u32) -> Result<(), ControlError> {
        self.kill(pid).map_err(control_error)
    }

    fn installed_target(&self) -> Option<InstalledTarget> {
        self.target.clone()
    }

    fn launch_installed(&mut self, path: &str, args: &[String]) -> Result<u32, ControlError> {
        self.launch_target(path, args).map_err(control_error)
    }
}

/// Where a program from this harness is staged on the agent: a fresh folder under
/// `apps/`, and the program's file name inside it.
fn launch_paths(program: &std::path::Path) -> Result<(String, String), ControlError> {
    let name = program
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && !n.contains(['/', '\\']) && *n != "." && *n != "..")
        .ok_or_else(|| {
            ControlError::Failed(format!(
                "{} has no file name to stage it under",
                program.display()
            ))
        })?;
    static LAUNCHES: AtomicU64 = AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dir = format!("apps/{stamp}-{}", LAUNCHES.fetch_add(1, Ordering::SeqCst));
    let rel = format!("{dir}/{name}");
    Ok((dir, rel))
}

/// A pending pairing attempt. The code is shown on both screens; `confirm` sends the
/// harness's confirmation, and the agent's UI must confirm too.
pub struct PairingAttempt {
    pub endpoint: String,
    pub identity: TlsIdentity,
    pub challenge: PairChallenge,
    pub code: String,
    started: Instant,
}

impl PairingAttempt {
    /// The code, while it can still pair with `agent`: it has not expired, and the agent is
    /// the same one (an agent that restarted has a new certificate and no challenge).
    pub fn live_code(&self, agent: &UnpairedAgent) -> Option<&str> {
        let live = self.started.elapsed() < Duration::from_millis(crate::pairing::PAIR_TIMEOUT_MS)
            && self.challenge.server_cert_fp == agent.server_fingerprint;
        live.then_some(self.code.as_str())
    }

    pub fn device_id(&self) -> &str {
        &self.challenge.device_id
    }

    pub fn confirm(&self) -> WbResult<PairStatus> {
        let (result, _, _) = one_shot(
            &self.endpoint,
            &self.identity,
            Some(&self.challenge.server_cert_fp),
            Op::PairConfirm {
                code: self.code.clone(),
            },
        )?;
        parse_value(result)
    }

    pub fn poll(&self) -> WbResult<PairStatus> {
        let (result, _, _) = one_shot(
            &self.endpoint,
            &self.identity,
            Some(&self.challenge.server_cert_fp),
            Op::PairPoll,
        )?;
        parse_value(result)
    }

    /// Handshakes with the agent using this attempt's identity and returns its Hello. The
    /// connection is not paired yet, so only Ping is sent.
    pub fn probe_hello(&self) -> WbResult<Hello> {
        let (_, hello, _) = one_shot(
            &self.endpoint,
            &self.identity,
            Some(&self.challenge.server_cert_fp),
            Op::Ping,
        )?;
        Ok(hello)
    }

    /// Waits until both sides have confirmed, up to the pairing timeout.
    pub fn wait_until_paired(&self, timeout: Duration) -> WbResult<PairStatus> {
        let status = self.confirm()?;
        if status.paired {
            return Ok(status);
        }
        let deadline = Instant::now() + timeout;
        loop {
            std::thread::sleep(Duration::from_millis(50));
            match self.poll() {
                Ok(status) if status.paired => return Ok(status),
                Ok(_) => {}
                Err(e) if e.code == "PairNotStarted" => {}
                Err(e) => return Err(e),
            }
            if Instant::now() >= deadline {
                return Err(TypedFailure::new(
                    "PairTimedOut",
                    "the agent did not confirm the pairing code in time",
                    "press Confirm on the game PC's agent window, or run it with --yes, then pair again",
                ));
            }
        }
    }

    /// Builds and saves the harness-side pairing record after a successful pair.
    pub fn save(&self) -> WbResult<HarnessPairing> {
        let pairing = self.record();
        pin_store::save_harness_pairing(&pairing)?;
        Ok(pairing)
    }

    fn record(&self) -> HarnessPairing {
        HarnessPairing {
            device_id: self.challenge.device_id.clone(),
            endpoint: self.endpoint.clone(),
            server_cert_der: self.challenge.server_cert_der.clone(),
            server_fingerprint: self.challenge.server_cert_fp.clone(),
            client_cert_der: pin_store::encode_der(&self.identity.cert_der),
            client_key_der: pin_store::encode_der(&self.identity.key_der),
            client_fingerprint: self.identity.fingerprint.clone(),
            agent_version: self.challenge.agent_version.clone(),
            protocol: self.challenge.protocol,
            paired_at: makingrest_wbcore::error::now_ms(),
        }
    }
}

/// Starts pairing: connects unpinned, records the agent's certificate and the six-digit
/// code, and returns an attempt the UI can display and confirm.
pub fn pair_begin(endpoint: &str) -> WbResult<PairingAttempt> {
    let endpoint = normalize_endpoint(endpoint);
    let identity = TlsIdentity::generate("makingrest-harness")?;
    let nonce = random_nonce();
    let op = Op::PairBegin {
        client_cert_fp: identity.fingerprint.clone(),
        client_nonce: nonce.clone(),
        client_cert_der: pin_store::encode_der(&identity.cert_der),
    };
    let (result, _hello, peer) = one_shot(&endpoint, &identity, None, op)?;
    let challenge: PairChallenge = parse_value(result)?;
    if peer.fingerprint != challenge.server_cert_fp {
        return Err(TypedFailure::new(
            "AgentTlsPinMismatch",
            "the pairing challenge's certificate does not match the TLS connection",
            "start pairing again; the LAN may be intercepting the connection",
        ));
    }
    let code = sas_code(
        &challenge.server_cert_fp,
        &identity.fingerprint,
        &challenge.server_nonce,
        &nonce,
    );
    Ok(PairingAttempt {
        endpoint,
        identity,
        challenge,
        code,
        started: Instant::now(),
    })
}

/// An agent that answers but is paired with no harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpairedAgent {
    pub endpoint: String,
    pub agent_version: String,
    pub server_fingerprint: String,
    /// This endpoint was paired before, with another certificate. Either the agent was
    /// reinstalled or something else answers there, so only a person may start pairing.
    pub identity_changed: bool,
}

/// What the harness knows about the agent at an endpoint.
#[derive(Debug, Clone)]
pub enum AgentState {
    /// No pairing is stored. The failure says why the endpoint did not answer, if one was given.
    NotPaired(Option<TypedFailure>),
    /// The agent is listening and waits for a harness to start pairing.
    AwaitingPairing(UnpairedAgent),
    Paired(HarnessPairing, Hello),
    Unreachable(HarnessPairing, TypedFailure),
}

/// Checks the stored pairing against the agent, and asks an agent this harness has no
/// usable pairing for whether it is waiting to be paired. Never starts pairing.
pub fn agent_state(endpoint: Option<&str>) -> WbResult<AgentState> {
    let Some(pairing) = load_pairing(endpoint)? else {
        let Some(endpoint) = endpoint else {
            return Ok(AgentState::NotPaired(None));
        };
        return Ok(match probe_unpaired(endpoint) {
            Ok(Some(agent)) => AgentState::AwaitingPairing(agent),
            Ok(None) => AgentState::NotPaired(None),
            Err(e) => AgentState::NotPaired(Some(e)),
        });
    };
    let failure = match probe_paired(endpoint) {
        Ok(hello) => return Ok(AgentState::Paired(pairing, hello)),
        Err(e) => e,
    };
    if matches!(
        failure.code.as_str(),
        "AgentUnpaired" | "AgentTlsPinMismatch"
    ) {
        let ep = endpoint.unwrap_or(&pairing.endpoint);
        if let Ok(Some(mut agent)) = probe_unpaired(ep) {
            agent.identity_changed = agent.endpoint == pairing.endpoint
                && agent.server_fingerprint != pairing.server_fingerprint;
            return Ok(AgentState::AwaitingPairing(agent));
        }
    }
    Ok(AgentState::Unreachable(pairing, failure))
}

/// Handshakes without a pairing. `None` means the agent is paired already.
fn probe_unpaired(endpoint: &str) -> WbResult<Option<UnpairedAgent>> {
    let endpoint = normalize_endpoint(endpoint);
    let identity = TlsIdentity::generate("makingrest-harness")?;
    let (_, hello, peer) = one_shot(&endpoint, &identity, None, Op::Ping)?;
    Ok(
        (hello.role == "agent" && hello.device_id.is_none()).then_some(UnpairedAgent {
            endpoint,
            agent_version: hello.version,
            server_fingerprint: peer.fingerprint,
            identity_changed: false,
        }),
    )
}

/// Begins pairing, confirms the code immediately, and waits for the agent side to
/// confirm. Returns the saved pairing and the six-digit code.
pub fn pair_now(endpoint: &str) -> WbResult<(HarnessPairing, String)> {
    let attempt = pair_begin(endpoint)?;
    let code = attempt.code.clone();
    attempt.wait_until_paired(Duration::from_secs(120))?;
    let pairing = attempt.save()?;
    Ok((pairing, code))
}

/// Loads the stored pairing for an endpoint (or the active one).
pub fn load_pairing(endpoint: Option<&str>) -> WbResult<Option<HarnessPairing>> {
    pin_store::load_pairing_for(endpoint)
}

/// Unpairs: asks the agent to forget this harness, then removes the local pairing file.
pub fn unpair(endpoint: Option<&str>) -> WbResult<()> {
    let pairing = load_pairing(endpoint)?.ok_or_else(|| {
        TypedFailure::new(
            "AgentUnpaired",
            "no paired agent is stored on this harness",
            "nothing to unpair",
        )
    })?;
    let ep = endpoint
        .map(normalize_endpoint)
        .unwrap_or_else(|| pairing.endpoint.clone());
    let desktop = RemoteDesktop::connect(&ep, pairing.clone())?;
    let result = desktop.request(Op::Unpair);
    pin_store::remove_harness_pairing(&pairing.device_id)?;
    result?;
    Ok(())
}

/// Handshakes with the paired agent and returns its `Hello`. Used by the target probe.
pub fn probe_paired(endpoint: Option<&str>) -> WbResult<Hello> {
    let pairing = load_pairing(endpoint)?.ok_or_else(|| {
        TypedFailure::new(
            "AgentUnpaired",
            "no paired agent is stored on this harness",
            "pair with `makingrest-wb agent pair --endpoint <host:port>` first",
        )
    })?;
    let ep = endpoint
        .map(normalize_endpoint)
        .unwrap_or_else(|| pairing.endpoint.clone());
    let identity = pairing.client_identity()?;
    let (stream, peer) = transport::connect(&ep, &identity, Duration::from_secs(3))
        .map_err(|e| map_connect_error(&ep, e))?;
    if peer.fingerprint != pairing.server_fingerprint {
        return Err(TypedFailure::new(
            "AgentTlsPinMismatch",
            format!("agent at {ep} presented a different certificate than the paired one"),
            "unpair and pair again if the game PC was reinstalled or its agent replaced",
        ));
    }
    let (stream, hello) = hello_exchange(
        stream,
        &identity,
        Some(&pairing.device_id),
        Duration::from_secs(5),
    )
    .map_err(|e| map_connect_error(&ep, e))?;
    drop(stream);
    if hello.role != "agent" {
        return Err(TypedFailure::new(
            "AgentBadHello",
            format!("peer introduced itself as {}", hello.role),
            "connect to the MakingRest agent, not another service",
        ));
    }
    match &hello.device_id {
        Some(device) if device != &pairing.device_id => Err(TypedFailure::new(
            "PairedToOtherHarness",
            format!(
                "agent is paired to device {device}, but this harness is {}",
                pairing.device_id
            ),
            "unpair and pair again from this harness",
        )),
        None => Err(TypedFailure::new(
            "AgentUnpaired",
            "the agent reports no pairing",
            "pair again from the harness",
        )),
        Some(_) => Ok(hello),
    }
}

fn map_connect_error(endpoint: &str, e: TypedFailure) -> TypedFailure {
    match e.code.as_str() {
        "AgentUnreachable" | "TlsHandshakeFailed" | "TlsConfigFailed" => TypedFailure::new(
            "AgentUnreachable",
            format!("could not reach the agent at {endpoint}: {}", e.message),
            "check the agent is running on the game PC, the endpoint is right, and the firewall allows TCP 43655 on private networks",
        ),
        _ => e,
    }
}

fn open_connection(
    endpoint: &str,
    identity: &TlsIdentity,
    pairing: &HarnessPairing,
) -> WbResult<Conn> {
    let (stream, peer) = transport::connect(endpoint, identity, Duration::from_secs(3))
        .map_err(|e| map_connect_error(endpoint, e))?;
    if peer.fingerprint != pairing.server_fingerprint {
        return Err(TypedFailure::new(
            "AgentTlsPinMismatch",
            format!("agent at {endpoint} presented a different certificate than the paired one"),
            "unpair and pair again if the game PC was reinstalled or its agent replaced",
        ));
    }
    let (stream, hello) = hello_exchange(
        stream,
        identity,
        Some(&pairing.device_id),
        Duration::from_secs(5),
    )
    .map_err(|e| map_connect_error(endpoint, e))?;
    if hello.role != "agent" {
        return Err(TypedFailure::new(
            "AgentBadHello",
            format!("peer introduced itself as {}", hello.role),
            "connect to the MakingRest agent, not another service",
        ));
    }
    if hello.protocol != PROTOCOL {
        return Err(TypedFailure::new(
            "AgentProtocolMismatch",
            format!(
                "agent speaks protocol {}, this harness supports {PROTOCOL}",
                hello.protocol
            ),
            format!(
                "Copy payload\\bin\\makingrest-agent.exe from MakingRest {} on the harness PC to the game PC and run it; if the protocol changed, pair again.",
                env!("CARGO_PKG_VERSION")
            ),
        ));
    }
    if hello.version != env!("CARGO_PKG_VERSION") {
        return Err(TypedFailure::new(
            "AgentStale",
            format!(
                "agent version {} does not match this harness {}",
                hello.version,
                env!("CARGO_PKG_VERSION")
            ),
            format!(
                "Copy payload\\bin\\makingrest-agent.exe from MakingRest {} on the harness PC to the game PC and run it; pairing is kept when the protocol is unchanged.",
                env!("CARGO_PKG_VERSION")
            ),
        ));
    }
    match &hello.device_id {
        Some(device) if device != &pairing.device_id => {
            return Err(TypedFailure::new(
                "PairedToOtherHarness",
                format!(
                    "agent is paired to device {device}, but this harness is {}",
                    pairing.device_id
                ),
                "unpair and pair again from this harness",
            ));
        }
        None => {
            return Err(TypedFailure::new(
                "AgentUnpaired",
                "the agent reports no pairing",
                "pair again from the harness",
            ));
        }
        _ => {}
    }
    // The connection is returned with the peer Hello already exchanged.
    Ok(Conn {
        stream,
        hello,
        used: Instant::now(),
    })
}

fn hello_exchange(
    mut stream: TlsStream,
    identity: &TlsIdentity,
    device_id: Option<&str>,
    timeout: Duration,
) -> WbResult<(TlsStream, Hello)> {
    stream.set_read_timeout(Some(timeout));
    stream.set_write_timeout(Some(timeout));
    let ours = Hello {
        protocol: PROTOCOL,
        version: env!("CARGO_PKG_VERSION").to_string(),
        role: "harness".into(),
        device_id: device_id.map(str::to_string),
        cert_fp: identity.fingerprint.clone(),
        capabilities: vec![],
    };
    framing::write_json(&mut stream, KIND_HELLO, &ours).map_err(|e| {
        TypedFailure::new(
            "AgentHandshakeFailed",
            e.to_string(),
            "reconnect to the agent",
        )
    })?;
    let hello: Hello = framing::read_json(&mut stream, Some(KIND_HELLO)).map_err(|e| {
        TypedFailure::new(
            "AgentHandshakeFailed",
            e.to_string(),
            "reconnect to the agent",
        )
    })?;
    Ok((stream, hello))
}

/// Connects, exchanges Hello, sends one request, reads one response, and returns the
/// result plus the server Hello and certificate.
fn one_shot(
    endpoint: &str,
    identity: &TlsIdentity,
    expected_server_fp: Option<&str>,
    op: Op,
) -> WbResult<(Value, Hello, PeerCert)> {
    let timeout = timeout_for(&op).max(Duration::from_secs(5));
    let (stream, peer) = transport::connect(endpoint, identity, Duration::from_secs(3))
        .map_err(|e| map_connect_error(endpoint, e))?;
    if let Some(expected) = expected_server_fp
        && peer.fingerprint != expected
    {
        return Err(TypedFailure::new(
            "AgentTlsPinMismatch",
            format!("agent at {endpoint} presented a different certificate than the paired one"),
            "unpair and pair again if the game PC was reinstalled or its agent replaced",
        ));
    }
    let (mut stream, hello) = hello_exchange(stream, identity, None, Duration::from_secs(5))?;
    stream.set_read_timeout(Some(timeout));
    stream.set_write_timeout(Some(timeout));
    let req = Request {
        id: 1,
        device_id: None,
        op,
    };
    framing::write_json(&mut stream, KIND_REQUEST, &req).map_err(|e| {
        TypedFailure::new(
            "AgentConnectionFailed",
            e.to_string(),
            "reconnect to the agent",
        )
    })?;
    let response: Response = framing::read_json(&mut stream, Some(KIND_RESPONSE)).map_err(|e| {
        TypedFailure::new(
            "AgentConnectionFailed",
            e.to_string(),
            "reconnect to the agent",
        )
    })?;
    let result = response.into_result().map_err(ErrorBody::into_typed)?;
    Ok((result, hello, peer))
}

fn parse_value<T: DeserializeOwned>(value: Value) -> WbResult<T> {
    serde_json::from_value(value).map_err(|e| {
        TypedFailure::new(
            "AgentBadResult",
            format!("agent returned an unexpected result: {e}"),
            "update the agent to match the harness",
        )
    })
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    crate::crypto::hex(&hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_too_large_for_one_reply_falls_back_to_single_captures() {
        let of = |code: &str| control_error(TypedFailure::new(code, "why", "what next"));
        assert!(matches!(
            of("RecordingTooLarge"),
            ControlError::Unsupported(_)
        ));
        assert!(matches!(of("Stopped"), ControlError::Stopped));
    }

    fn names_in(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    /// An agent that offers `capabilities`, serves `connections` in turn, and answers each
    /// request with what `reply` gives, or not at all. Joining it gives the requests.
    fn scripted_agent(
        capabilities: &[&str],
        connections: usize,
        mut reply: impl FnMut(&Op) -> Option<Value> + Send + 'static,
    ) -> (RemoteDesktop, std::thread::JoinHandle<Vec<Op>>) {
        let agent = TlsIdentity::generate("agent").unwrap();
        let harness = TlsIdentity::generate("harness").unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap().to_string();
        let pairing = HarnessPairing {
            device_id: "device".into(),
            endpoint: endpoint.clone(),
            server_cert_der: pin_store::encode_der(&agent.cert_der),
            server_fingerprint: agent.fingerprint.clone(),
            client_cert_der: pin_store::encode_der(&harness.cert_der),
            client_key_der: pin_store::encode_der(&harness.key_der),
            client_fingerprint: harness.fingerprint.clone(),
            agent_version: env!("CARGO_PKG_VERSION").into(),
            protocol: PROTOCOL,
            paired_at: 0,
        };
        let hello = Hello {
            protocol: PROTOCOL,
            version: env!("CARGO_PKG_VERSION").into(),
            role: "agent".into(),
            device_id: Some("device".into()),
            cert_fp: agent.fingerprint.clone(),
            capabilities: capabilities.iter().map(|c| c.to_string()).collect(),
        };
        let served = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..connections {
                let (sock, _) = listener.accept().unwrap();
                let (mut stream, _) =
                    transport::accept(sock, &agent, Duration::from_secs(10)).unwrap();
                let _: Hello = framing::read_json(&mut stream, Some(KIND_HELLO)).unwrap();
                framing::write_json(&mut stream, KIND_HELLO, &hello).unwrap();
                while let Ok(request) =
                    framing::read_json::<_, Request>(&mut stream, Some(KIND_REQUEST))
                {
                    if let Some(value) = reply(&request.op) {
                        let response = Response::ok(request.id, value);
                        framing::write_json(&mut stream, KIND_RESPONSE, &response).unwrap();
                    }
                    seen.push(request.op);
                }
            }
            seen
        });
        (RemoteDesktop::connect(&endpoint, pairing).unwrap(), served)
    }

    fn spec_of(bytes: &[u8]) -> Value {
        serde_json::json!(StageSpec {
            path: r"C:\Game\game.exe".into(),
            size: bytes.len() as u64,
            sha256: sha256_hex(bytes),
        })
    }

    #[test]
    fn an_agent_without_file_reads_is_refused_before_any_request() {
        let out = tempfile::tempdir().unwrap();
        let (d, served) = scripted_agent(&["launch_target", CAP_RECORD], 1, |_| None);
        let e = d
            .fetch_target_file("x.exe", &out.path().join("x.exe"), 100, &StopSignal::new())
            .unwrap_err();
        assert_eq!(e.code, "AgentTooOld");
        drop(d);
        assert_eq!(served.join().unwrap(), []);
        assert!(names_in(out.path()).is_empty());
    }

    #[test]
    fn a_reply_with_the_wrong_offset_length_or_encoding_is_refused() {
        let encode = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        for (offset, data, code) in [
            (1, encode(b"0123"), "AgentBadResult"),
            (0, encode(b"01234"), "AgentBadResult"),
            (0, "not base64!".into(), "AgentBadResult"),
            (0, encode(b"012"), "TargetFileChanged"),
            (0, String::new(), "TargetFileChanged"),
        ] {
            let out = tempfile::tempdir().unwrap();
            let chunk = serde_json::json!({"offset": offset, "data": data});
            let (d, served) = scripted_agent(&[CAP_READ_TARGET], 1, move |op| {
                Some(match op {
                    Op::TargetFileInfo { .. } => spec_of(b"0123"),
                    _ => chunk.clone(),
                })
            });
            let e = d
                .fetch_target_file("x.exe", &out.path().join("x.exe"), 100, &StopSignal::new())
                .unwrap_err();
            assert_eq!(e.code, code, "{offset} {data}");
            assert!(names_in(out.path()).is_empty());
            drop(d);
            assert_eq!(served.join().unwrap().len(), 2);
        }
    }

    #[test]
    fn a_fetch_stopped_while_the_agent_reads_hangs_up_and_the_next_request_reconnects() {
        let out = tempfile::tempdir().unwrap();
        let stop = StopSignal::new();
        let person = stop.clone();
        // The agent never answers the read, so only the stop can end it.
        let (d, served) = scripted_agent(&[CAP_READ_TARGET], 2, move |op| match op {
            Op::TargetFileInfo { .. } => Some(spec_of(b"0123")),
            Op::ReadTargetFile { .. } => {
                person.request();
                None
            }
            _ => Some(Value::Null),
        });
        let e = d
            .fetch_target_file("x.exe", &out.path().join("x.exe"), 100, &stop)
            .unwrap_err();
        assert_eq!(e.code, "Stopped");
        assert!(names_in(out.path()).is_empty());
        d.request(Op::Ping).unwrap();
        drop(d);
        assert_eq!(served.join().unwrap().len(), 3);
    }

    /// Runs `test` with a desktop paired to a real agent that has a game declared, a file
    /// of the game that takes three chunks, and an empty folder to copy to.
    #[cfg(windows)]
    fn with_game_agent(test: impl FnOnce(&RemoteDesktop, &Path, &Path)) {
        use crate::server::{AgentServer, AgentServerConfig, BindMode};
        use std::sync::atomic::AtomicBool;

        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("Games").join("Fixture Game");
        let out = root.path().join("out");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir(&out).unwrap();
        let exe = game.join("game.exe");
        std::fs::write(&exe, b"program").unwrap();
        let data = game.join("data.dat");
        let bytes: Vec<u8> = (0..2 * MAX_READ_CHUNK + 1000)
            .map(|i| (i % 251) as u8)
            .collect();
        std::fs::write(&data, bytes).unwrap();

        let config = AgentServerConfig {
            bind: BindMode::Loopback,
            port: 0,
            auto_confirm: true,
            staging_root: root.path().join("staging"),
            pairing_path: root.path().join("agent").join("pairing.json"),
            log_path: root.path().join("agent").join("agent.log"),
            agent_version: env!("CARGO_PKG_VERSION").into(),
            identity: TlsIdentity::generate("makingrest-agent").unwrap(),
            pair_timeout_ms: 120_000,
        };
        let done = Arc::new(AtomicBool::new(false));
        let done_in = done.clone();
        let (tell, told) = std::sync::mpsc::channel();
        let served = std::thread::spawn(move || {
            let desktop = makingrest_control::FakeDesktop::new(Vec::new());
            let (mut server, addr) = AgentServer::bind(config, Box::new(desktop)).unwrap();
            tell.send(addr.to_string()).unwrap();
            server.serve_until(&done_in);
        });
        let endpoint = told.recv().unwrap();
        let attempt = pair_begin(&endpoint).unwrap();
        attempt.wait_until_paired(Duration::from_secs(5)).unwrap();
        // Not saved, which would need this process's MAKINGREST_HOME.
        let d = RemoteDesktop::connect(&endpoint, attempt.record())
            .unwrap()
            .with_target(exe.to_str(), game.to_str())
            .unwrap();
        test(&d, &data, &out);
        drop(d);
        done.store(true, Ordering::SeqCst);
        served.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_fetch_stopped_between_chunks_leaves_no_file_and_can_be_repeated() {
        with_game_agent(|d, data, out| {
            let (remote, dest) = (data.to_str().unwrap(), out.join("data.dat"));
            let stop = StopSignal::new();
            let mut chunks = 0;
            let e = d
                .fetch_with(remote, &dest, u64::MAX, &stop, &mut |_| {
                    chunks += 1;
                    assert_eq!(names_in(out).len(), 1, "the copy is under way");
                    assert!(!dest.exists());
                    stop.request();
                })
                .unwrap_err();
            assert_eq!((e.code.as_str(), chunks), ("Stopped", 1));
            assert!(names_in(out).is_empty());

            d.fetch_target_file(remote, &dest, u64::MAX, &StopSignal::new())
                .unwrap();
            assert!(std::fs::read(&dest).unwrap() == std::fs::read(data).unwrap());
            assert_eq!(names_in(out), ["data.dat"]);
        });
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_changes_or_shrinks_during_a_fetch_is_refused() {
        with_game_agent(|d, data, out| {
            let (remote, dest) = (data.to_str().unwrap(), out.join("data.dat"));
            std::fs::write(&dest, b"earlier copy").unwrap();
            let mut same_size = std::fs::read(data).unwrap();
            *same_size.last_mut().unwrap() ^= 1;
            for update in [same_size, b"short".to_vec()] {
                let e = d
                    .fetch_with(remote, &dest, u64::MAX, &StopSignal::new(), &mut |at| {
                        if at == u64::from(MAX_READ_CHUNK) {
                            std::fs::write(data, &update).unwrap();
                        }
                    })
                    .unwrap_err();
                assert_eq!(e.code, "TargetFileChanged");
                // The copy from before is still there, and nothing else.
                assert_eq!(names_in(out), ["data.dat"]);
                assert_eq!(std::fs::read(&dest).unwrap(), b"earlier copy");
            }
        });
    }

    #[cfg(windows)]
    #[test]
    fn a_fetch_goes_on_after_the_idle_connection_closes() {
        with_game_agent(|d, data, out| {
            let dest = out.join("data.dat");
            let mut closed = 0;
            d.fetch_with(
                data.to_str().unwrap(),
                &dest,
                u64::MAX,
                &StopSignal::new(),
                &mut |at| {
                    if at == u64::from(MAX_READ_CHUNK) {
                        // A slow write on this side: wait until the connection is let go.
                        let waiting = Instant::now();
                        while d.conn.lock().unwrap().is_some() {
                            assert!(waiting.elapsed() < Duration::from_secs(30));
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        closed += 1;
                    }
                },
            )
            .unwrap();
            assert_eq!(closed, 1);
            assert!(std::fs::read(&dest).unwrap() == std::fs::read(data).unwrap());
        });
    }
}
