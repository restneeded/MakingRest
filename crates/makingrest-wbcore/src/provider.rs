//! Local memory providers and the record of each attempt to use one.

use crate::error::{TypedFailure, WbResult};
use crate::ids::BinaryId;
use crate::menu::valid_slug;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;

/// The failure code when the bridge is asked for but none is set up.
pub const BRIDGE_NOT_CONFIGURED: &str = "BridgeNotConfigured";

/// The variable that carries the run's bridge settings, as JSON, to the workbench helper.
pub const BRIDGE_ENV: &str = "MAKINGREST_BRIDGE";

/// The bridge catalog version this build reads.
pub const BRIDGE_CATALOG_VERSION: u32 = 1;

const DEFAULT_TIMEOUT_MS: u64 = 5_000;
const MAX_TIMEOUT_MS: u64 = 300_000;
const DEFAULT_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MIN_MESSAGE_BYTES: usize = 4 * 1024;
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
/// Room kept in a message for everything except its hex data.
const ENVELOPE_BYTES: usize = 256;

/// A local memory provider. DMA is a separate mode, not a local provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderId {
    /// A handle to the target process.
    #[default]
    Process,
    /// The bridge command the user configured.
    ConfiguredBridge,
}

/// What is known about a provider. Being installed or configured is still `Unprobed`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatus {
    /// No read of the target has settled it either way.
    #[default]
    Unprobed,
    /// A read of the target succeeded.
    Validated,
    Failed,
    Unsupported,
    NotConfigured,
}

impl ProviderStatus {
    /// Whether live memory can be claimed. Only a validated read counts.
    pub fn is_available(self) -> bool {
        self == Self::Validated
    }
}

/// How far an attempt to use a provider got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStage {
    /// Finding the provider and its configuration.
    Configure,
    /// Opening the process or starting the bridge.
    Open,
    /// Agreeing on a protocol with the bridge.
    Handshake,
    /// Reading the target's memory.
    Read,
}

/// How an attempt's stage ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptOutcome {
    Succeeded,
    Failed,
    Unsupported,
    NotConfigured,
}

/// One attempt to use a provider: the stage it reached and how that ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAttempt {
    pub provider: ProviderId,
    pub stage: AttemptStage,
    pub outcome: AttemptOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<TypedFailure>,
}

impl ProviderAttempt {
    /// A stage that succeeded, or failed with `error`.
    pub fn new(provider: ProviderId, stage: AttemptStage, error: Option<TypedFailure>) -> Self {
        let outcome = match error.as_ref().map(|e| e.code.as_str()) {
            None => AttemptOutcome::Succeeded,
            Some("Unsupported") => AttemptOutcome::Unsupported,
            Some(BRIDGE_NOT_CONFIGURED) => AttemptOutcome::NotConfigured,
            Some(_) => AttemptOutcome::Failed,
        };
        Self {
            provider,
            stage,
            outcome,
            error,
        }
    }

    /// The status this attempt supports. Success before `Read` proves nothing yet.
    pub fn status(&self) -> ProviderStatus {
        match (self.outcome, self.stage) {
            (AttemptOutcome::Succeeded, AttemptStage::Read) => ProviderStatus::Validated,
            (AttemptOutcome::Succeeded, _) => ProviderStatus::Unprobed,
            (AttemptOutcome::Failed, _) => ProviderStatus::Failed,
            (AttemptOutcome::Unsupported, _) => ProviderStatus::Unsupported,
            (AttemptOutcome::NotConfigured, _) => ProviderStatus::NotConfigured,
        }
    }
}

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

    /// Tells these settings from any others. It is a hash, because arguments may hold secrets.
    pub fn fingerprint(&self) -> Option<String> {
        let settings = serde_json::to_vec(self).ok()?;
        Some(BinaryId::of_bytes(&settings).0)
    }

    /// The most memory one read or write can carry within the message limit.
    pub fn max_data_bytes(&self) -> usize {
        self.max_message_bytes.saturating_sub(ENVELOPE_BYTES) / 2
    }
}

/// A versioned list of named bridges. It is separate from the single configured bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeCatalog {
    /// Always written out. Only `BRIDGE_CATALOG_VERSION` is supported.
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<NamedBridge>,
}

/// One bridge in a catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedBridge {
    /// A slug that stays the same when the name changes.
    pub id: String,
    /// The name shown to people.
    pub name: String,
    pub config: BridgeConfig,
}

impl BridgeCatalog {
    /// Checks the version and every entry without touching the file system.
    pub fn validate(&self) -> WbResult<()> {
        let invalid = |message: String, fix: &str| {
            Err(TypedFailure::new("BridgeCatalogInvalid", message, fix))
        };
        if self.version != BRIDGE_CATALOG_VERSION {
            return invalid(
                format!("bridge catalog version {} is not supported", self.version),
                "use version = 1",
            );
        }
        let mut seen = HashSet::new();
        for entry in &self.entries {
            let id = &entry.id;
            if !valid_slug(id) {
                return invalid(
                    format!("the bridge id `{id}` is not a safe slug"),
                    "use lowercase letters, digits, '-' or '_', starting with a letter or digit",
                );
            }
            if !seen.insert(id.as_str()) {
                return invalid(
                    format!("the bridge id `{id}` is used more than once"),
                    "give every bridge its own id",
                );
            }
            if entry.name.trim().is_empty() {
                return invalid(
                    format!("the bridge `{id}` has no name"),
                    "give the bridge a name",
                );
            }
            entry.config.validate().map_err(|mut e| {
                e.message = format!("bridge `{id}`: {}", e.message);
                e
            })?;
        }
        Ok(())
    }
}
