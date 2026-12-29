//! The paired LAN agent: screen, windows, UI tree, input, OCR, staging, launch, kill, and
//! reading the declared game's program files. It never reads memory. The harness talks to it
//! with `RemoteDesktop`, which implements the existing `Desktop` trait, so no tool schema
//! changes.

pub mod approval;
pub mod client;
pub mod control_pipe;
pub mod crypto;
pub mod firewall;
pub mod framing;
pub mod install;
pub mod installer_ui;
pub mod log;
pub mod pairing;
pub mod pin_store;
pub mod protocol;
pub mod sas;
pub mod server;
pub mod shortcut;
pub mod tls;
pub mod transport;
pub mod uninstall;

pub use client::{PairingAttempt, RemoteDesktop, pair_now};
pub use crypto::TlsIdentity;
pub use framing::{FrameError, read_frame, write_frame};
pub use pairing::PairingState;
pub use pin_store::{AgentPairing, HarnessPairing};
pub use protocol::{
    AGENT_EXE, DEFAULT_PORT, ErrorBody, Hello, Op, PROTOCOL, PairChallenge, PairStatus, Request,
    Response, StageSpec, WireCapture, WireCaptureTarget,
};
pub use server::{AgentServer, AgentServerConfig, BindMode};
pub use transport::{PeerCert, TlsStream, accept, connect};

/// Capture-card preferences read by the target capture probe; the agent itself is not
/// involved. `MAKINGREST_CAPTURE_CARD` names a configured capture device.
pub fn dma_config() -> Result<DmaPrefs, makingrest_wbcore::TypedFailure> {
    Ok(DmaPrefs {
        capture_device: std::env::var("MAKINGREST_CAPTURE_CARD")
            .ok()
            .filter(|v| !v.trim().is_empty()),
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DmaPrefs {
    pub capture_device: Option<String>,
}
