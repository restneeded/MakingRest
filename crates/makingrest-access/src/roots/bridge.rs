//! The memory bridge a user supplies: its configuration, messages, and running process.
//!
//! Each message is one line of JSON. A request carries the protocol version and an ID,
//! and its response must repeat both. Bytes travel as hex. The bridge reads requests from
//! stdin, answers on stdout, and should exit when stdin closes.

use super::{AttemptStage, MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The only protocol version this build speaks.
pub const BRIDGE_PROTOCOL_VERSION: u32 = 2;

const DEFAULT_TIMEOUT_MS: u64 = 5_000;
const MAX_TIMEOUT_MS: u64 = 300_000;
const DEFAULT_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MIN_MESSAGE_BYTES: usize = 4 * 1024;
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
/// Room kept in a message for everything except its hex data.
const ENVELOPE_BYTES: usize = 256;
/// How much of the bridge's own error text is kept.
const ERROR_TEXT_CHARS: usize = 300;
/// How long a working bridge gets to exit by itself once its stdin closes.
const EXIT_GRACE: Duration = Duration::from_millis(500);
/// How long to wait for a killed bridge. One stuck in its driver may never exit.
const KILL_WAIT: Duration = Duration::from_secs(1);

/// How to run the bridge. Arguments are passed as written, never through a shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeConfig {
    /// An absolute path to the bridge program.
    pub executable: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    /// How long one request may take.
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// The longest message accepted in either direction.
    #[serde(default = "default_message_bytes")]
    pub max_message_bytes: usize,
}

fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}

fn default_message_bytes() -> usize {
    DEFAULT_MESSAGE_BYTES
}

impl BridgeConfig {
    /// Checks the settings without touching the file system.
    pub fn validate(&self) -> WbResult<()> {
        let invalid = |message: String, fix: &str| {
            Err(TypedFailure::new("BridgeConfigInvalid", message, fix))
        };
        let shown = self.executable.display();
        if !self.executable.is_absolute() {
            return invalid(
                format!("the bridge executable `{shown}` is not an absolute path"),
                "give the full path to the bridge program",
            );
        }
        // Windows runs batch files through cmd.exe, which parses arguments again.
        if self
            .executable
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("bat") || ext.eq_ignore_ascii_case("cmd"))
        {
            return invalid(
                format!("the bridge executable `{shown}` is a batch file"),
                "point to the bridge program itself",
            );
        }
        if !(1..=MAX_TIMEOUT_MS).contains(&self.timeout_ms) {
            return invalid(
                format!("a bridge timeout of {} ms is out of range", self.timeout_ms),
                "use a timeout from 1 to 300000 ms",
            );
        }
        if !(MIN_MESSAGE_BYTES..=MAX_MESSAGE_BYTES).contains(&self.max_message_bytes) {
            return invalid(
                format!(
                    "a bridge message limit of {} bytes is out of range",
                    self.max_message_bytes
                ),
                "use a message limit from 4096 to 67108864 bytes",
            );
        }
        Ok(())
    }

    /// The most memory one read or write can carry within the message limit.
    pub fn max_data_bytes(&self) -> usize {
        self.max_message_bytes.saturating_sub(ENVELOPE_BYTES) / 2
    }
}

/// What the harness asks the bridge to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum BridgeOp {
    /// Attach to the target.
    Hello {
        pid: u32,
    },
    Read {
        address: u64,
        len: usize,
    },
    Write {
        address: u64,
        #[serde(with = "hex_data")]
        data: Vec<u8>,
    },
    /// List the loaded modules. Only sent to a bridge that said it can.
    Modules,
    /// List the memory regions. Only sent to a bridge that said it can.
    Regions,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeRequest {
    pub version: u32,
    pub id: u64,
    pub request: BridgeOp,
}

/// What the bridge answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum BridgeReply {
    /// Answers `hello` with what the bridge can do besides reading.
    Ready {
        writable: bool,
        modules: bool,
        regions: bool,
    },
    /// Answers `read` with exactly the bytes asked for.
    Data {
        #[serde(with = "hex_data")]
        data: Vec<u8>,
    },
    /// Answers `write` with the number of bytes written.
    Written { len: usize },
    /// Answers `modules` with every loaded module.
    Modules { modules: Vec<BridgeModule> },
    /// Answers `regions` with every memory region.
    Regions { regions: Vec<BridgeRegion> },
    /// The request failed.
    Error {
        kind: BridgeErrorKind,
        message: String,
    },
}

/// One module as the bridge sends it. Every field is required.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeModule {
    pub name: String,
    pub base: u64,
    pub size: u64,
    /// Empty when the bridge does not know it.
    pub path: String,
}

impl BridgeModule {
    fn check(&self) -> WbResult<()> {
        if self.name.trim().is_empty() {
            return Err(malformed(format!(
                "the module at 0x{:x} has no name",
                self.base
            )));
        }
        check_extent("module", self.base, self.size)
    }
}

impl From<BridgeModule> for ModuleInfo {
    fn from(module: BridgeModule) -> Self {
        Self {
            name: module.name,
            base: module.base,
            size: module.size,
            path: module.path,
        }
    }
}

/// One region as the bridge sends it. Every field is required.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeRegion {
    pub base: u64,
    pub size: u64,
    /// `noaccess`, `r`, `rw`, `rwc`, `x`, `rx`, `rwx`, or `rwxc`, with `+guard` after it for
    /// a guard page.
    pub protection: String,
    /// `commit` or `reserve`.
    pub state: String,
    /// `image`, `mapped`, `private`, or `free`.
    pub kind: String,
}

impl BridgeRegion {
    /// `Region` finds access rights by looking for letters, so other words could pass for
    /// rights the region does not have.
    fn check(&self) -> WbResult<()> {
        let protection = self
            .protection
            .strip_suffix("+guard")
            .unwrap_or(&self.protection);
        let known = matches!(
            protection,
            "noaccess" | "r" | "rw" | "rwc" | "x" | "rx" | "rwx" | "rwxc"
        ) && matches!(self.state.as_str(), "commit" | "reserve")
            && matches!(self.kind.as_str(), "image" | "mapped" | "private" | "free");
        if !known {
            return Err(malformed(format!(
                "the region at 0x{:x} has an unknown protection, state, or kind",
                self.base
            )));
        }
        check_extent("region", self.base, self.size)
    }
}

impl From<BridgeRegion> for Region {
    fn from(region: BridgeRegion) -> Self {
        Self {
            base: region.base,
            size: region.size,
            protection: region.protection,
            state: region.state,
            kind: region.kind,
        }
    }
}

fn check_extent(what: &str, base: u64, size: u64) -> WbResult<()> {
    if size == 0 || base.checked_add(size - 1).is_none() {
        return Err(malformed(format!(
            "the {what} at 0x{base:x} has a bad size of {size}"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeErrorKind {
    Failed,
    /// The bridge cannot do this at all.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeResponse {
    pub version: u32,
    pub id: u64,
    pub response: BridgeReply,
}

/// The version alone, so another version is named as such whatever else it changed.
#[derive(Deserialize)]
struct VersionOnly {
    version: u32,
}

impl BridgeRequest {
    pub fn new(id: u64, request: BridgeOp) -> Self {
        Self {
            version: BRIDGE_PROTOCOL_VERSION,
            id,
            request,
        }
    }

    /// The line to send, with its newline. Refuses a request that is too large, or whose
    /// response would be.
    pub fn encode(&self, config: &BridgeConfig) -> WbResult<Vec<u8>> {
        let data_len = match &self.request {
            BridgeOp::Hello { .. } | BridgeOp::Modules | BridgeOp::Regions => 0,
            BridgeOp::Read { len, .. } => *len,
            BridgeOp::Write { data, .. } => data.len(),
        };
        let limit = config.max_data_bytes();
        if data_len > limit {
            return Err(too_large(format!(
                "a bridge request for {data_len} bytes is over the {limit} byte limit"
            )));
        }
        let mut line = serde_json::to_vec(self)
            .map_err(|e| malformed(format!("could not encode the request: {e}")))?;
        line.push(b'\n');
        Ok(line)
    }

    /// Checks one response line against this request. Only a complete answer to exactly
    /// this request succeeds.
    pub fn decode_response(&self, line: &[u8], config: &BridgeConfig) -> WbResult<BridgeReply> {
        if line.len() > config.max_message_bytes {
            return Err(too_large(format!(
                "a bridge response of {} bytes is over the {} byte limit",
                line.len(),
                config.max_message_bytes
            )));
        }
        let version = serde_json::from_slice::<VersionOnly>(line)
            .map_err(|e| malformed(e.to_string()))?
            .version;
        if version != self.version {
            return Err(TypedFailure::new(
                "BridgeVersionMismatch",
                format!(
                    "the bridge answered with protocol version {version}, expected {}",
                    self.version
                ),
                "use a bridge built for this protocol version",
            ));
        }
        let response: BridgeResponse =
            serde_json::from_slice(line).map_err(|e| malformed(e.to_string()))?;
        if response.id != self.id {
            return Err(TypedFailure::new(
                "BridgeIdMismatch",
                format!(
                    "the bridge answered request {}, expected {}",
                    response.id, self.id
                ),
                "make the bridge repeat the ID of the request it answers",
            ));
        }
        match (&self.request, &response.response) {
            (_, BridgeReply::Error { kind, message }) => {
                return Err(self.reported_error(*kind, message));
            }
            (BridgeOp::Hello { .. }, BridgeReply::Ready { .. }) => {}
            (BridgeOp::Read { address, len }, BridgeReply::Data { data }) => {
                if data.len() < *len {
                    return Err(TypedFailure::partial_read(*len, data.len(), *address));
                }
                if data.len() > *len {
                    return Err(malformed(format!(
                        "asked for {len} bytes, got {}",
                        data.len()
                    )));
                }
            }
            (BridgeOp::Write { address, data }, BridgeReply::Written { len }) => {
                if *len < data.len() {
                    return Err(TypedFailure::new(
                        "PartialWrite",
                        format!(
                            "wanted to write {} bytes at 0x{address:x}, wrote {len}",
                            data.len()
                        ),
                        "read the address back before trying again",
                    ));
                }
                if *len > data.len() {
                    return Err(malformed(format!(
                        "sent {} bytes to write, but {len} were reported",
                        data.len()
                    )));
                }
            }
            // A process always has modules and regions, so an empty list is not an answer.
            (BridgeOp::Modules, BridgeReply::Modules { modules }) => {
                if modules.is_empty() {
                    return Err(malformed("the module list is empty"));
                }
                modules.iter().try_for_each(BridgeModule::check)?;
            }
            (BridgeOp::Regions, BridgeReply::Regions { regions }) => {
                if regions.is_empty() {
                    return Err(malformed("the region list is empty"));
                }
                regions.iter().try_for_each(BridgeRegion::check)?;
            }
            _ => return Err(malformed("the result does not answer this request")),
        }
        Ok(response.response)
    }

    /// The failure for an error the bridge reported. The bridge never picks the code.
    fn reported_error(&self, kind: BridgeErrorKind, message: &str) -> TypedFailure {
        let text: String = message.chars().take(ERROR_TEXT_CHARS).collect();
        if kind == BridgeErrorKind::Unsupported {
            return TypedFailure::unsupported(
                format!("the bridge does not support this request: {text}"),
                "use a bridge that supports it",
            );
        }
        match &self.request {
            BridgeOp::Hello { pid } => TypedFailure::new(
                "BridgeFailed",
                format!("the bridge could not attach to process {pid}: {text}"),
                "check the bridge and its driver are working",
            ),
            BridgeOp::Read { address, len } => TypedFailure::read_failed(*address, *len, text),
            BridgeOp::Write { address, .. } => TypedFailure::write_failed(*address, text),
            BridgeOp::Modules => TypedFailure::new(
                "ModulesUnavailable",
                format!("the bridge could not list modules: {text}"),
                "check that the process is still alive",
            ),
            BridgeOp::Regions => TypedFailure::new(
                "RegionsUnavailable",
                format!("the bridge could not list memory regions: {text}"),
                "check that the process is still alive",
            ),
        }
    }
}

fn malformed(reason: impl std::fmt::Display) -> TypedFailure {
    TypedFailure::new(
        "BridgeMalformed",
        format!("the bridge message is not valid: {reason}"),
        "make the bridge follow the protocol, one JSON message per line",
    )
}

fn too_large(message: String) -> TypedFailure {
    TypedFailure::new(
        "BridgeTooLarge",
        message,
        "use smaller requests or raise the bridge's `max_message_bytes`",
    )
}

/// Target memory through a running bridge. Dropping it stops the bridge.
#[derive(Debug)]
pub struct BridgeRoot {
    config: BridgeConfig,
    pid: u32,
    writable: bool,
    lists_modules: bool,
    lists_regions: bool,
    link: Mutex<Link>,
}

impl BridgeRoot {
    /// Starts the bridge and has it attach to the target. This never opens the target
    /// itself, whether or not the bridge works.
    pub fn connect(config: BridgeConfig, pid: u32) -> WbResult<Self> {
        Self::connect_staged(config, pid, &mut Vec::new())
    }

    /// `connect`, adding each stage to `reached` as it begins.
    pub(super) fn connect_staged(
        config: BridgeConfig,
        pid: u32,
        reached: &mut Vec<AttemptStage>,
    ) -> WbResult<Self> {
        reached.push(AttemptStage::Configure);
        config.validate()?;
        reached.push(AttemptStage::Open);
        let mut link = Link::start(&config)?;
        reached.push(AttemptStage::Handshake);
        match link.request(&config, BridgeOp::Hello { pid })? {
            BridgeReply::Ready {
                writable,
                modules,
                regions,
            } => Ok(Self {
                config,
                pid,
                writable,
                lists_modules: modules,
                lists_regions: regions,
                link: Mutex::new(link),
            }),
            _ => Err(malformed("the result does not answer this request")),
        }
    }

    fn request(&self, op: BridgeOp) -> WbResult<BridgeReply> {
        self.link
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .request(&self.config, op)
    }
}

impl MemoryAccess for BridgeRoot {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "bridge".into(),
            pid: Some(self.pid),
            writable: self.writable,
            detail: Some(self.config.executable.display().to_string()),
        }
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        if !self.lists_regions {
            return Err(TypedFailure::unsupported(
                "the bridge does not list memory regions",
                "use an address you already know",
            ));
        }
        match self.request(BridgeOp::Regions)? {
            BridgeReply::Regions { regions } => Ok(regions.into_iter().map(Into::into).collect()),
            _ => Err(malformed("the result does not answer this request")),
        }
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        if !self.lists_modules {
            return Err(TypedFailure::unsupported(
                "the bridge does not list modules",
                "use an absolute address",
            ));
        }
        match self.request(BridgeOp::Modules)? {
            BridgeReply::Modules { modules } => Ok(modules.into_iter().map(Into::into).collect()),
            _ => Err(malformed("the result does not answer this request")),
        }
    }

    /// Reads exactly `len` bytes or fails.
    fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
        check_range(addr, len)?;
        if len == 0 {
            return Ok(Vec::new());
        }
        match self.request(BridgeOp::Read { address: addr, len })? {
            BridgeReply::Data { data } => Ok(data),
            _ => Err(malformed("the result does not answer this request")),
        }
    }

    fn write(&self, addr: u64, bytes: &[u8]) -> WbResult<()> {
        if !self.writable {
            return Err(TypedFailure::unsupported(
                "the bridge is read-only",
                "use a bridge that can write",
            ));
        }
        check_range(addr, bytes.len())?;
        if bytes.is_empty() {
            return Ok(());
        }
        let data = bytes.to_vec();
        self.request(BridgeOp::Write {
            address: addr,
            data,
        })?;
        Ok(())
    }
}

/// Refuses a range that runs past the last address.
fn check_range(addr: u64, len: usize) -> WbResult<()> {
    if addr.checked_add(len.saturating_sub(1) as u64).is_none() {
        return Err(TypedFailure::invalid_argument(
            format!("{len} bytes at 0x{addr:x} run past the end of the address space"),
            "check the address and length",
        ));
    }
    Ok(())
}

/// The bridge process and the thread that talks to it. Pipes have no timeouts, so the
/// thread does the blocking work and this side stops waiting when time is up.
#[derive(Debug)]
struct Link {
    child: Child,
    /// `None` once the bridge is stopped.
    requests: Option<Sender<Vec<u8>>>,
    responses: Receiver<io::Result<Vec<u8>>>,
    next_id: u64,
}

impl Link {
    fn start(config: &BridgeConfig) -> WbResult<Self> {
        let mut command = Command::new(&config.executable);
        command
            .args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|e| {
            TypedFailure::new(
                "BridgeStartFailed",
                format!("could not start `{}`: {e}", config.executable.display()),
                "check the bridge path and that it runs on this computer",
            )
        })?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let (requests, inbox) = channel();
        let (outbox, responses) = channel();
        let limit = config.max_message_bytes;
        std::thread::spawn(move || {
            exchange(stdin, BufReader::new(stdout), &inbox, &outbox, limit);
        });
        Ok(Self {
            child,
            requests: Some(requests),
            responses,
            next_id: 1,
        })
    }

    /// Sends one request and waits for its answer. A failure that leaves the two sides out
    /// of step stops the bridge, so a late answer is never taken for another request.
    fn request(&mut self, config: &BridgeConfig, op: BridgeOp) -> WbResult<BridgeReply> {
        let request = BridgeRequest::new(self.next_id, op);
        let line = request.encode(config)?;
        self.next_id += 1;
        let result = self
            .exchange_line(line, Duration::from_millis(config.timeout_ms))
            .and_then(|line| request.decode_response(&line, config));
        // Every other code comes from a well-formed answer to this request.
        if result.as_ref().is_err_and(|e| e.code.starts_with("Bridge")) {
            self.stop(Duration::ZERO);
        }
        result
    }

    fn exchange_line(&self, line: Vec<u8>, timeout: Duration) -> WbResult<Vec<u8>> {
        let sent = self.requests.as_ref().is_some_and(|r| r.send(line).is_ok());
        if !sent {
            return Err(closed("it was stopped after an earlier failure"));
        }
        match self.responses.recv_timeout(timeout) {
            Ok(Ok(line)) => Ok(line),
            Ok(Err(e)) => Err(closed(e)),
            Err(RecvTimeoutError::Disconnected) => Err(closed("its pipes closed")),
            Err(RecvTimeoutError::Timeout) => Err(TypedFailure::new(
                "BridgeTimeout",
                format!(
                    "the bridge did not answer within {} ms",
                    timeout.as_millis()
                ),
                "check the bridge is working or raise its `timeout_ms`",
            )),
        }
    }

    /// Closes the bridge's stdin, and kills it if it is still running after `grace`.
    fn stop(&mut self, grace: Duration) {
        self.requests = None;
        if !self.exits_within(grace) {
            let _ = self.child.kill();
            self.exits_within(KILL_WAIT);
        }
    }

    fn exits_within(&mut self, limit: Duration) -> bool {
        let start = Instant::now();
        loop {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return true;
            }
            if start.elapsed() >= limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // A bridge that is already stopped gets no second grace period.
        let grace = self
            .requests
            .as_ref()
            .map_or(Duration::ZERO, |_| EXIT_GRACE);
        self.stop(grace);
    }
}

/// Writes each request and reads one line back, until either side closes.
fn exchange(
    mut stdin: ChildStdin,
    mut stdout: BufReader<ChildStdout>,
    requests: &Receiver<Vec<u8>>,
    responses: &Sender<io::Result<Vec<u8>>>,
    limit: usize,
) {
    for request in requests {
        let response = stdin
            .write_all(&request)
            .and_then(|()| stdin.flush())
            .and_then(|()| read_line(&mut stdout, limit));
        let failed = response.is_err();
        if responses.send(response).is_err() || failed {
            return;
        }
    }
}

/// One line without its newline. A longer line than `limit` is cut one byte past it, which
/// is enough for `decode_response` to refuse it.
fn read_line(stdout: &mut impl BufRead, limit: usize) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    stdout.take(limit as u64 + 1).read_until(b'\n', &mut line)?;
    if line.last() == Some(&b'\n') {
        line.pop();
    } else if line.len() <= limit {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "it exited before answering",
        ));
    }
    Ok(line)
}

fn closed(reason: impl std::fmt::Display) -> TypedFailure {
    TypedFailure::new(
        "BridgeClosed",
        format!("the bridge is not running: {reason}"),
        "check the bridge program, then open it again",
    )
}

/// Bytes as plain hex digits: no prefix, spaces, or odd length.
mod hex_data {
    use makingrest_wbcore::ids::{hex, unhex};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex(data))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        if !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(D::Error::custom("data is not plain hex"));
        }
        unhex(&text).map_err(D::Error::custom)
    }
}
