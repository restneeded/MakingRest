//! Pairing state machine (agent side). Pairing is single-use, expires after two minutes,
//! allows three code attempts, and needs a confirm action on both sides before it becomes
//! paired.

use crate::crypto::{random_device_id, random_nonce};
use crate::protocol::{PROTOCOL, PairStatus};
use crate::sas::{code as sas_code, code_matches};
use makingrest_wbcore::TypedFailure;
use serde::{Deserialize, Serialize};

/// Pairing expires after two minutes.
pub const PAIR_TIMEOUT_MS: u64 = 120_000;
/// Three wrong codes abort the pairing challenge.
pub const MAX_ATTEMPTS: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Challenge {
    client_fp: String,
    client_cert_der: Vec<u8>,
    client_nonce: String,
    server_nonce: String,
    code: String,
    created_at: u64,
    attempts: u32,
    client_confirmed: bool,
    server_confirmed: bool,
}

/// The established pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedInfo {
    pub device_id: String,
    pub client_fp: String,
    pub client_cert_der: Vec<u8>,
    pub paired_at: u64,
}

/// Agent-side pairing state.
#[derive(Debug, Clone)]
pub struct PairingState {
    server_fp: String,
    device_id: String,
    auto_confirm: bool,
    timeout_ms: u64,
    challenge: Option<Challenge>,
    paired: Option<PairedInfo>,
}

impl PairingState {
    /// A fresh, unpaired state with a newly generated device id.
    pub fn fresh(server_fp: impl Into<String>, auto_confirm: bool) -> Self {
        Self {
            server_fp: server_fp.into(),
            device_id: random_device_id(),
            auto_confirm,
            timeout_ms: PAIR_TIMEOUT_MS,
            challenge: None,
            paired: None,
        }
    }

    /// Restores a paired state from the agent's pairing file.
    pub fn from_paired(
        server_fp: impl Into<String>,
        device_id: impl Into<String>,
        client_fp: impl Into<String>,
        client_cert_der: Vec<u8>,
        paired_at: u64,
    ) -> Self {
        let device_id = device_id.into();
        Self {
            server_fp: server_fp.into(),
            device_id: device_id.clone(),
            auto_confirm: false,
            timeout_ms: PAIR_TIMEOUT_MS,
            challenge: None,
            paired: Some(PairedInfo {
                device_id,
                client_fp: client_fp.into(),
                client_cert_der,
                paired_at,
            }),
        }
    }

    pub fn with_timeout_ms(mut self, ms: u64) -> Self {
        self.timeout_ms = ms;
        self
    }

    pub fn with_auto_confirm(mut self, auto: bool) -> Self {
        self.auto_confirm = auto;
        self
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn server_fp(&self) -> &str {
        &self.server_fp
    }

    pub fn is_paired(&self) -> bool {
        self.paired.is_some()
    }

    pub fn paired_info(&self) -> Option<&PairedInfo> {
        self.paired.as_ref()
    }

    /// The six-digit code currently displayed, if a challenge is active.
    pub fn code(&self) -> Option<&str> {
        self.challenge.as_ref().map(|c| c.code.as_str())
    }

    /// Starts a pairing challenge. Returns the server nonce; the caller builds the
    /// `PairChallenge` reply. The code is derived from both fingerprints and nonces.
    pub fn begin(
        &mut self,
        client_fp: &str,
        client_nonce: &str,
        client_cert_der: Vec<u8>,
        now_ms: u64,
    ) -> Result<String, TypedFailure> {
        if self.paired.is_some() {
            return Err(TypedFailure::new(
                "AlreadyPaired",
                "this agent is already paired",
                "unpair on the harness (`makingrest-wb agent unpair`) before pairing another harness",
            ));
        }
        let server_nonce = random_nonce();
        let code = sas_code(&self.server_fp, client_fp, &server_nonce, client_nonce);
        self.challenge = Some(Challenge {
            client_fp: client_fp.to_string(),
            client_cert_der,
            client_nonce: client_nonce.to_string(),
            server_nonce: server_nonce.clone(),
            code,
            created_at: now_ms,
            attempts: 0,
            client_confirmed: false,
            server_confirmed: self.auto_confirm,
        });
        Ok(server_nonce)
    }

    /// The harness confirmed the code. Needs the agent's confirm too before it pairs.
    pub fn confirm_client(
        &mut self,
        client_fp: &str,
        code: &str,
        now_ms: u64,
    ) -> Result<PairStatus, TypedFailure> {
        if self.paired.is_some() {
            return Ok(PairStatus {
                paired: true,
                pending: false,
                code_hint: None,
            });
        }
        let Some(challenge) = self.challenge.as_mut() else {
            return Err(TypedFailure::new(
                "PairNotStarted",
                "no pairing challenge is active",
                "start pairing from the harness (`makingrest-wb agent pair --endpoint <host:port>`)",
            ));
        };
        if now_ms.saturating_sub(challenge.created_at) > self.timeout_ms {
            self.challenge = None;
            return Err(TypedFailure::new(
                "PairExpired",
                "the pairing code expired after two minutes",
                "start pairing again from the harness",
            ));
        }
        if challenge.client_fp != client_fp {
            return Err(TypedFailure::new(
                "PairClientMismatch",
                "this connection's certificate does not match the pairing challenge",
                "start pairing again from the harness without restarting it",
            ));
        }
        if !code_matches(code.trim(), &challenge.code) {
            challenge.attempts += 1;
            let left = MAX_ATTEMPTS.saturating_sub(challenge.attempts);
            if left == 0 {
                self.challenge = None;
                return Err(TypedFailure::new(
                    "PairAborted",
                    "three wrong pairing codes were entered",
                    "start pairing again and compare the six digits on both screens",
                ));
            }
            return Err(TypedFailure::new(
                "PairWrongCode",
                format!("the pairing code did not match ({left} attempts left)"),
                "compare the six digits shown on the game PC and the harness and try again",
            ));
        }
        challenge.client_confirmed = true;
        self.maybe_finalize(now_ms)
    }

    /// The person on the game machine pressed Confirm. If the harness already confirmed,
    /// this establishes the pairing.
    pub fn confirm_agent(&mut self, now_ms: u64) -> Result<PairStatus, TypedFailure> {
        if self.paired.is_some() {
            return Ok(PairStatus {
                paired: true,
                pending: false,
                code_hint: None,
            });
        }
        let Some(challenge) = self.challenge.as_mut() else {
            return Err(TypedFailure::new(
                "PairNotStarted",
                "no pairing challenge is active",
                "wait for the harness to start pairing",
            ));
        };
        if now_ms.saturating_sub(challenge.created_at) > self.timeout_ms {
            self.challenge = None;
            return Err(TypedFailure::new(
                "PairExpired",
                "the pairing code expired after two minutes",
                "start pairing again from the harness",
            ));
        }
        challenge.server_confirmed = true;
        self.maybe_finalize(now_ms)
    }

    /// Polls the current pairing status; `pending` means one side still has to confirm.
    pub fn poll(&mut self, now_ms: u64) -> Result<PairStatus, TypedFailure> {
        if self.paired.is_some() {
            return Ok(PairStatus {
                paired: true,
                pending: false,
                code_hint: None,
            });
        }
        let Some(challenge) = self.challenge.as_ref() else {
            return Ok(PairStatus {
                paired: false,
                pending: true,
                code_hint: None,
            });
        };
        if now_ms.saturating_sub(challenge.created_at) > self.timeout_ms {
            self.challenge = None;
            return Err(TypedFailure::new(
                "PairExpired",
                "the pairing code expired after two minutes",
                "start pairing again from the harness",
            ));
        }
        self.maybe_finalize(now_ms)
    }

    fn maybe_finalize(&mut self, now_ms: u64) -> Result<PairStatus, TypedFailure> {
        let Some(challenge) = self.challenge.as_ref() else {
            return Ok(PairStatus {
                paired: self.paired.is_some(),
                pending: true,
                code_hint: None,
            });
        };
        if challenge.client_confirmed && challenge.server_confirmed {
            let info = PairedInfo {
                device_id: self.device_id.clone(),
                client_fp: challenge.client_fp.clone(),
                client_cert_der: challenge.client_cert_der.clone(),
                paired_at: now_ms,
            };
            self.paired = Some(info);
            self.challenge = None;
            Ok(PairStatus {
                paired: true,
                pending: false,
                code_hint: None,
            })
        } else {
            Ok(PairStatus {
                paired: false,
                pending: true,
                code_hint: None,
            })
        }
    }

    /// Whether a request from `client_fp` with `device_id` is allowed.
    pub fn verify(&self, device_id: Option<&str>, client_fp: &str) -> bool {
        let Some(paired) = &self.paired else {
            return false;
        };
        device_id == Some(paired.device_id.as_str()) && paired.client_fp == client_fp
    }

    pub fn unpair(&mut self) {
        self.paired = None;
        self.challenge = None;
    }
}

/// Protocol supported by this build (convenience for pairing files).
pub fn supported_protocol() -> u32 {
    PROTOCOL
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sas::code;

    fn setup(auto: bool) -> (PairingState, String) {
        let state = PairingState::fresh("server-fp", auto);
        let server_nonce = state
            .clone()
            .begin("client-fp", "client-n", b"cert".to_vec(), 1_000)
            .unwrap();
        let _ = server_nonce;
        (state, String::new())
    }

    fn begun(auto: bool, now: u64) -> (PairingState, String) {
        let mut state = PairingState::fresh("server-fp", auto);
        let server_nonce = state
            .begin("client-fp", "client-n", b"cert".to_vec(), now)
            .unwrap();
        let code = code("server-fp", "client-fp", &server_nonce, "client-n");
        (state, code)
    }

    #[test]
    fn both_confirm_actions_are_required_and_pairing_is_single_use() {
        let (mut state, code) = begun(false, 1_000);
        assert_eq!(state.code(), Some(code.as_str()));
        assert!(state.poll(1_000).unwrap().pending);
        let status = state.confirm_client("client-fp", &code, 1_001).unwrap();
        assert!(status.pending);
        assert!(!state.is_paired());
        let status = state.confirm_agent(1_002).unwrap();
        assert!(status.paired);
        assert!(state.is_paired());
        assert!(state.verify(Some(state.device_id()), "client-fp"));
        assert!(!state.verify(Some("other"), "client-fp"));
        assert!(!state.verify(Some(state.device_id()), "other-fp"));

        // A second pairing request returns AlreadyPaired.
        let err = state
            .begin("client-fp", "n2", b"cert".to_vec(), 2_000)
            .unwrap_err();
        assert_eq!(err.code, "AlreadyPaired");
        state.unpair();
        assert!(!state.is_paired());
        assert!(
            state
                .begin("client-fp", "n2", b"cert".to_vec(), 2_000)
                .is_ok()
        );
    }

    #[test]
    fn expiry_and_three_wrong_codes_are_typed() {
        let (mut state, code) = begun(false, 1_000);
        let err = state
            .confirm_client("client-fp", &code, 1_000 + PAIR_TIMEOUT_MS + 1)
            .unwrap_err();
        assert_eq!(err.code, "PairExpired");

        let (mut state, _code) = begun(false, 1_000);
        for _ in 0..2 {
            let err = state
                .confirm_client("client-fp", "000000", 1_001)
                .unwrap_err();
            assert_eq!(err.code, "PairWrongCode");
        }
        let err = state
            .confirm_client("client-fp", "000000", 1_001)
            .unwrap_err();
        assert_eq!(err.code, "PairAborted");
        assert!(state.code().is_none());
    }

    #[test]
    fn auto_confirm_pairs_on_the_first_harness_confirm() {
        let (mut state, code) = begun(true, 1_000);
        let status = state.confirm_client("client-fp", &code, 1_000).unwrap();
        assert!(status.paired);
        assert!(state.is_paired());
    }

    #[test]
    fn a_different_client_certificate_cannot_confirm() {
        let (mut state, code) = begun(false, 1_000);
        let err = state.confirm_client("other-fp", &code, 1_001).unwrap_err();
        assert_eq!(err.code, "PairClientMismatch");
        let _ = setup(false);
    }
}
