//! A small stdio MCP client.
//!
//! Messages are JSON-RPC 2.0, one per line, as the MCP stdio transport defines. A reader
//! thread turns each line into a message on a channel, so a request can wait with a
//! timeout and give up early when the run is stopped. Requests the server sends (such
//! as `ping`) are answered, notifications are noted, and lines that are not JSON (a
//! stray warning printed by a package manager, say) are skipped.

use serde_json::{Value, json};
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

/// The protocol version asked for in `initialize`. Servers answer with the one they use.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// How often a waiting request looks at the cancel check.
const POLL: Duration = Duration::from_millis(50);
/// How long a server gets to exit after its input is closed, before it is ended.
const EXIT_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub enum McpError {
    Io(String),
    Timeout {
        method: String,
        secs: u64,
    },
    Cancelled,
    /// The server closed its output. Holds the end of its error log, when known.
    Closed(String),
    Rpc {
        code: i64,
        message: String,
    },
    Protocol(String),
}

impl fmt::Display for McpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            McpError::Io(e) => write!(f, "could not talk to the REA server: {e}"),
            McpError::Timeout { method, secs } => {
                write!(f, "the REA server did not answer {method} within {secs}s")
            }
            McpError::Cancelled => f.write_str("the call was stopped"),
            McpError::Closed(tail) if tail.is_empty() => f.write_str("the REA server exited"),
            McpError::Closed(tail) => write!(f, "the REA server exited: {tail}"),
            McpError::Rpc { code, message } => write!(f, "REA error {code}: {message}"),
            McpError::Protocol(e) => write!(f, "unexpected reply from the REA server: {e}"),
        }
    }
}

impl std::error::Error for McpError {}

/// How to start a server.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    /// Where the server's error output goes. Without one it is dropped.
    pub stderr_log: Option<PathBuf>,
}

enum Incoming {
    Message(Value),
    Closed,
}

/// A connected server.
pub struct McpClient {
    writer: Option<Box<dyn Write + Send>>,
    rx: Receiver<Incoming>,
    next_id: u64,
    child: Option<Child>,
    stderr_log: Option<PathBuf>,
    closed: bool,
    /// The server said its tool list changed, so a cached list is stale.
    pub tools_changed: bool,
    /// The server reported progress on the call being waited for.
    progressed: bool,
    /// Lines from the server that were not JSON.
    pub noise_lines: u64,
    /// `serverInfo` from `initialize`.
    pub server_info: Value,
}

impl fmt::Debug for McpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpClient")
            .field("server_info", &self.server_info)
            .finish()
    }
}

impl McpClient {
    /// A client over any pair of streams. `connect` and the tests use it.
    pub fn over(reader: Box<dyn Read + Send>, writer: Box<dyn Write + Send>) -> Self {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let text = line.trim();
                        if text.is_empty() {
                            continue;
                        }
                        let message = serde_json::from_str::<Value>(text)
                            .unwrap_or_else(|_| json!({"__noise": true}));
                        if tx.send(Incoming::Message(message)).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(Incoming::Closed);
        });
        Self {
            writer: Some(writer),
            rx,
            next_id: 1,
            child: None,
            stderr_log: None,
            closed: false,
            tools_changed: false,
            progressed: false,
            noise_lines: 0,
            server_info: Value::Null,
        }
    }

    /// Starts the server process. `initialize` still has to be called.
    pub fn spawn(cmd: &ServerCommand) -> Result<Self, McpError> {
        let mut command = Command::new(&cmd.program);
        command
            .args(&cmd.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        for (key, value) in &cmd.env {
            command.env(key, value);
        }
        if let Some(dir) = &cmd.cwd {
            command.current_dir(dir);
        }
        match &cmd.stderr_log {
            Some(path) => {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let file = std::fs::File::create(path)
                    .map_err(|e| McpError::Io(format!("{}: {e}", path.display())))?;
                command.stderr(file);
            }
            None => {
                command.stderr(Stdio::null());
            }
        }
        no_window(&mut command);
        let mut child = command
            .spawn()
            .map_err(|e| McpError::Io(format!("could not start {}: {e}", cmd.program.display())))?;
        let stdout = child.stdout.take().expect("stdout was piped");
        let stdin = child.stdin.take().expect("stdin was piped");
        let mut client = Self::over(Box::new(stdout), Box::new(stdin));
        client.child = Some(child);
        client.stderr_log = cmd.stderr_log.clone();
        Ok(client)
    }

    /// The MCP handshake: `initialize`, then the `initialized` notification.
    pub fn initialize(
        &mut self,
        timeout: Duration,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, McpError> {
        let result = self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "makingrest", "version": env!("CARGO_PKG_VERSION")},
            }),
            timeout,
            cancel,
        )?;
        self.server_info = result.get("serverInfo").cloned().unwrap_or(Value::Null);
        self.notify("notifications/initialized", json!({}))?;
        Ok(result)
    }

    /// Every tool the server offers, following `nextCursor` across pages.
    pub fn list_tools(
        &mut self,
        timeout: Duration,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<Value>, McpError> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        // A server that keeps handing back cursors is cut off rather than followed forever.
        for _ in 0..64 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let page = self.request("tools/list", params, timeout, cancel)?;
            match page.get("tools").and_then(Value::as_array) {
                Some(list) => tools.extend(list.iter().cloned()),
                None => return Err(McpError::Protocol("tools/list had no `tools`".into())),
            }
            cursor = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty())
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        self.tools_changed = false;
        Ok(tools)
    }

    /// Calls a tool and returns the raw MCP result (`content`, `structuredContent`,
    /// `isError`). A tool that fails reports `isError` in the result, not as an error here.
    pub fn call_tool(
        &mut self,
        name: &str,
        arguments: Value,
        timeout: Duration,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, McpError> {
        self.request(
            "tools/call",
            json!({"name": name, "arguments": arguments}),
            timeout,
            cancel,
        )
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), McpError> {
        self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    /// Sends a request and waits for its answer.
    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, McpError> {
        if self.closed {
            return Err(McpError::Closed(self.stderr_tail()));
        }
        let id = self.next_id;
        self.next_id += 1;
        // Asks the server to report progress on a tool call. A server that does keeps the
        // call alive: the time limit counts from its last report, not from the start.
        let mut params = params;
        if method == "tools/call"
            && let Some(map) = params.as_object_mut()
        {
            map.insert("_meta".into(), json!({"progressToken": id}));
        }
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let mut deadline = Instant::now() + timeout;
        self.progressed = false;
        loop {
            if cancel() {
                self.cancel_request(id, "stopped by the run");
                return Err(McpError::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                self.cancel_request(id, "timed out");
                return Err(McpError::Timeout {
                    method: method.to_string(),
                    secs: timeout.as_secs(),
                });
            }
            let wait = (deadline - now).min(POLL);
            match self.rx.recv_timeout(wait) {
                Ok(Incoming::Message(message)) => {
                    if let Some(answer) = self.handle(message, id)? {
                        return answer;
                    }
                    if std::mem::take(&mut self.progressed) {
                        deadline = Instant::now() + timeout;
                    }
                }
                Ok(Incoming::Closed) | Err(RecvTimeoutError::Disconnected) => {
                    self.closed = true;
                    return Err(McpError::Closed(self.stderr_tail()));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// Deals with one incoming message. Returns the answer when it is the reply to `id`.
    #[allow(clippy::type_complexity)]
    fn handle(
        &mut self,
        message: Value,
        id: u64,
    ) -> Result<Option<Result<Value, McpError>>, McpError> {
        if message.get("__noise").is_some() {
            self.noise_lines += 1;
            return Ok(None);
        }
        let method = message.get("method").and_then(Value::as_str);
        let msg_id = message.get("id");
        match (method, msg_id) {
            // A request from the server.
            (Some(method), Some(their_id)) => {
                let reply = if method == "ping" {
                    json!({"jsonrpc": "2.0", "id": their_id, "result": {}})
                } else {
                    json!({"jsonrpc": "2.0", "id": their_id, "error": {"code": -32601, "message": format!("makingrest does not support {method}")}})
                };
                self.write(&reply)?;
                Ok(None)
            }
            // A notification.
            (Some(method), None) => {
                if method == "notifications/tools/list_changed" {
                    self.tools_changed = true;
                }
                if method == "notifications/progress"
                    && message["params"]["progressToken"].as_u64() == Some(id)
                {
                    self.progressed = true;
                }
                Ok(None)
            }
            // A reply.
            (None, Some(reply_id)) => {
                if reply_id.as_u64() != Some(id) {
                    // A late answer to a request that already timed out or was cancelled.
                    return Ok(None);
                }
                if let Some(error) = message.get("error") {
                    return Ok(Some(Err(McpError::Rpc {
                        code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
                        message: error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("no message")
                            .to_string(),
                    })));
                }
                match message.get("result") {
                    Some(result) => Ok(Some(Ok(result.clone()))),
                    None => Ok(Some(Err(McpError::Protocol(
                        "a reply with neither result nor error".into(),
                    )))),
                }
            }
            (None, None) => Ok(None),
        }
    }

    fn cancel_request(&mut self, id: u64, reason: &str) {
        let _ = self.notify(
            "notifications/cancelled",
            json!({"requestId": id, "reason": reason}),
        );
    }

    fn write(&mut self, message: &Value) -> Result<(), McpError> {
        let Some(writer) = self.writer.as_mut() else {
            return Err(McpError::Closed(String::new()));
        };
        let mut line = message.to_string();
        line.push('\n');
        writer
            .write_all(line.as_bytes())
            .and_then(|_| writer.flush())
            .map_err(|e| {
                self.closed = true;
                McpError::Io(e.to_string())
            })
    }

    /// The last few lines the server wrote to its error log.
    fn stderr_tail(&self) -> String {
        let Some(path) = &self.stderr_log else {
            return String::new();
        };
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let start = lines.len().saturating_sub(3);
        crate::clip(&lines[start..].join(" | "), 400)
    }

    /// Whether the server process is still running. Always true for a client over plain
    /// streams until its output closes.
    pub fn alive(&mut self) -> bool {
        if self.closed {
            return false;
        }
        match self.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => true,
        }
    }

    /// Closes the server's input, waits briefly for it to exit, and ends it (and anything
    /// it started) if it does not.
    pub fn shutdown(&mut self) {
        self.writer = None;
        self.closed = true;
        let Some(mut child) = self.child.take() else {
            return;
        };
        let deadline = Instant::now() + EXIT_GRACE;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        kill_tree(&mut child);
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Ends a process and, on Windows, the processes it started (a disassembler REA
/// launched, for example).
pub(crate) fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let mut taskkill = Command::new("taskkill");
        taskkill
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        no_window(&mut taskkill);
        // Started, not waited for: on some Windows builds taskkill takes a minute to give
        // up, and the server should not hold a stop up that long.
        let _ = taskkill.spawn();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Keeps a console window from opening when the desktop app starts the server.
fn no_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::MockServer;

    fn never() -> bool {
        false
    }

    #[test]
    fn the_handshake_lists_tools_across_pages_and_calls_one() {
        let server = MockServer::new(MockServer::sample_tools()).page_size(2);
        let mut client = server.connect();
        client.initialize(Duration::from_secs(5), &never).unwrap();
        assert_eq!(client.server_info["name"], "mock-rea");
        let tools = client.list_tools(Duration::from_secs(5), &never).unwrap();
        assert_eq!(tools.len(), MockServer::sample_tools().len());
        let result = client
            .call_tool(
                "echo",
                json!({"text": "hi"}),
                Duration::from_secs(5),
                &never,
            )
            .unwrap();
        assert_eq!(result["content"][0]["text"], "hi");
        assert!(client.noise_lines >= 1, "the mock prints one line of noise");
    }

    #[test]
    fn a_call_that_reports_progress_is_not_cut_off() {
        let server = MockServer::new(MockServer::sample_tools());
        let mut client = server.connect();
        client.initialize(Duration::from_secs(5), &never).unwrap();
        // 1.2 s of work with a 400 ms limit: it answers, since it keeps saying it is busy.
        let slept = client
            .call_tool(
                "sleep",
                json!({"ms": 1200, "progress": true}),
                Duration::from_millis(400),
                &never,
            )
            .unwrap();
        assert_eq!(slept["content"][0]["text"], "slept");
        // The same work without reports is cut off at the limit.
        let silent = client
            .call_tool(
                "sleep",
                json!({"ms": 1200}),
                Duration::from_millis(400),
                &never,
            )
            .unwrap_err();
        assert!(matches!(silent, McpError::Timeout { .. }), "{silent:?}");
    }

    #[test]
    fn errors_timeouts_and_cancellation_come_back_as_errors() {
        let server = MockServer::new(MockServer::sample_tools());
        let mut client = server.connect();
        client.initialize(Duration::from_secs(5), &never).unwrap();
        let err = client
            .request("no/such", json!({}), Duration::from_secs(5), &never)
            .unwrap_err();
        assert!(matches!(err, McpError::Rpc { code: -32601, .. }));

        let slow = client
            .call_tool(
                "sleep",
                json!({"ms": 2000}),
                Duration::from_millis(200),
                &never,
            )
            .unwrap_err();
        assert!(matches!(slow, McpError::Timeout { .. }), "{slow:?}");

        let stop = std::sync::atomic::AtomicBool::new(false);
        let started = Instant::now();
        let check = || {
            if started.elapsed() > Duration::from_millis(100) {
                stop.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            stop.load(std::sync::atomic::Ordering::SeqCst)
        };
        let cancelled = client
            .call_tool(
                "sleep",
                json!({"ms": 2000}),
                Duration::from_secs(10),
                &check,
            )
            .unwrap_err();
        assert_eq!(cancelled, McpError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(1));

        // The late answers to the abandoned calls are skipped, not taken as this reply.
        let ok = client
            .call_tool(
                "echo",
                json!({"text": "after"}),
                Duration::from_secs(5),
                &never,
            )
            .unwrap();
        assert_eq!(ok["content"][0]["text"], "after");
    }

    #[test]
    fn a_server_that_exits_is_reported_as_closed() {
        let server = MockServer::new(MockServer::sample_tools());
        let mut client = server.connect();
        client.initialize(Duration::from_secs(5), &never).unwrap();
        let err = client
            .call_tool("exit", json!({}), Duration::from_secs(5), &never)
            .unwrap_err();
        assert!(matches!(err, McpError::Closed(_)), "{err:?}");
        assert!(!client.alive());
        let again = client
            .call_tool("echo", json!({"text": "x"}), Duration::from_secs(5), &never)
            .unwrap_err();
        assert!(matches!(again, McpError::Closed(_)));
    }
}
