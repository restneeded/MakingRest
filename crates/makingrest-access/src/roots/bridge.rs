//! Configuration and messages for the memory bridge a user supplies.
//!
//! Each message is one line of JSON. A request carries the protocol version and an ID,
//! and its response must repeat both. Bytes travel as hex. Nothing here starts a process.

use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The only protocol version this build speaks.
pub const BRIDGE_PROTOCOL_VERSION: u32 = 1;

const DEFAULT_TIMEOUT_MS: u64 = 5_000;
const MAX_TIMEOUT_MS: u64 = 300_000;
const DEFAULT_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MIN_MESSAGE_BYTES: usize = 4 * 1024;
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
/// Room kept in a message for everything except its hex data.
const ENVELOPE_BYTES: usize = 256;
/// How much of the bridge's own error text is kept.
const ERROR_TEXT_CHARS: usize = 300;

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
    /// Answers `hello`.
    Ready { writable: bool },
    /// Answers `read` with exactly the bytes asked for.
    Data {
        #[serde(with = "hex_data")]
        data: Vec<u8>,
    },
    /// Answers `write` with the number of bytes written.
    Written { len: usize },
    /// The request failed.
    Error {
        kind: BridgeErrorKind,
        message: String,
    },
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
            BridgeOp::Hello { .. } => 0,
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
