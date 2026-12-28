//! Typed failures. Every failure has a stable code, a message, and a concrete repair.

use crate::provider::ProviderAttempt;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A typed failure shape shared by every helper and returned as JSON on stdout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypedFailure {
    pub code: String,
    pub message: String,
    pub fix: String,
    /// The stages reached when a memory provider could not be opened. The last one failed
    /// with this failure, so its own `error` is left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<ProviderAttempt>,
}

impl TypedFailure {
    pub fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            fix: fix.into(),
            attempts: Vec::new(),
        }
    }

    pub fn with_attempts(mut self, mut attempts: Vec<ProviderAttempt>) -> Self {
        for attempt in &mut attempts {
            attempt.error = None;
        }
        self.attempts = attempts;
        self
    }

    pub fn process_not_found(pid: u32) -> Self {
        Self::new(
            "ProcessNotFound",
            format!("no process with pid {pid}"),
            "check the pid with `makingrest-wb target probe --pid <pid>` or launch the game first",
        )
    }

    pub fn process_not_running(name: &str) -> Self {
        Self::new(
            "ProcessNotRunning",
            format!("no process named {name} is running"),
            "start the target, or pass its pid with --pid",
        )
    }

    pub fn access_denied(pid: u32) -> Self {
        Self::new(
            "AccessDenied",
            format!("access to process {pid} was denied"),
            "run the harness elevated, or choose a read root the anti-cheat allows (CE or driver)",
        )
    }

    pub fn module_not_found(module: &str) -> Self {
        Self::new(
            "ModuleNotFound",
            format!("module {module} is not loaded in the target"),
            "list modules with `makingrest-wb mem modules --pid <pid>` and check the name",
        )
    }

    pub fn read_failed(addr: u64, len: usize, reason: impl Into<String>) -> Self {
        Self::new(
            "ReadFailed",
            format!(
                "could not read {len} bytes at 0x{addr:x}: {}",
                reason.into()
            ),
            "check the address is mapped and the read root allows it",
        )
    }

    pub fn partial_read(wanted: usize, got: usize, addr: u64) -> Self {
        Self::new(
            "PartialRead",
            format!("wanted {wanted} bytes at 0x{addr:x}, got {got}"),
            "read fewer bytes or check the region boundary",
        )
    }

    pub fn pointer_unreadable(step: usize, at: u64, reason: impl Into<String>) -> Self {
        Self::new(
            "PointerUnreadable",
            format!(
                "pointer step {step} at 0x{at:x} could not be read: {}",
                reason.into()
            ),
            "re-check the base and offsets; a null or stale pointer stops the chain",
        )
    }

    pub fn write_failed(addr: u64, reason: impl Into<String>) -> Self {
        Self::new(
            "WriteFailed",
            format!("could not write at 0x{addr:x}: {}", reason.into()),
            "check the read root is writable and the page protection allows writes",
        )
    }

    pub fn unsupported(what: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::new("Unsupported", what, fix)
    }

    pub fn invalid_argument(message: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::new("InvalidArgument", message, fix)
    }

    pub fn binary_changed(old: &str, new: &str) -> Self {
        Self::new(
            "BinaryChanged",
            format!("the loaded module hash {new} differs from the session binary {old}"),
            "run `makingrest-wb db carry --from <old> --to <new binary>`",
        )
    }

    pub fn not_found(
        code: impl Into<String>,
        message: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self::new(code, message, fix)
    }
}

impl fmt::Display for TypedFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} (fix: {})", self.code, self.message, self.fix)
    }
}

impl std::error::Error for TypedFailure {}

pub type WbResult<T> = Result<T, TypedFailure>;
