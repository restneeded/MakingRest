//! Local memory providers and the record of each attempt to use one.

use crate::error::TypedFailure;
use serde::{Deserialize, Serialize};

/// The failure code when the bridge is asked for but none is set up.
pub const BRIDGE_NOT_CONFIGURED: &str = "BridgeNotConfigured";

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
