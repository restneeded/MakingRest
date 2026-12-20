//! Certificates, fingerprints, and random nonces. Each side generates a self-signed cert
//! on first run; the pairing code binds both fingerprints and both nonces.

use makingrest_wbcore::TypedFailure;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A side's certificate and private key, both DER.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TlsIdentity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: String,
}

impl TlsIdentity {
    /// Generates a self-signed ECDSA P-256 certificate via rcgen.
    pub fn generate(common_name: &str) -> Result<Self, TypedFailure> {
        let key = rcgen::KeyPair::generate().map_err(|e| {
            TypedFailure::new(
                "CertGenerateFailed",
                format!("could not generate a certificate key: {e}"),
                "try again; if it persists, check the system randomness source",
            )
        })?;
        let params = rcgen::CertificateParams::new(vec![common_name.to_string()]).map_err(|e| {
            TypedFailure::new(
                "CertGenerateFailed",
                format!("could not build certificate parameters: {e}"),
                "report this as a bug",
            )
        })?;
        let cert = params.self_signed(&key).map_err(|e| {
            TypedFailure::new(
                "CertGenerateFailed",
                format!("could not self-sign the certificate: {e}"),
                "report this as a bug",
            )
        })?;
        let cert_der = cert.der().to_vec();
        let key_der = key.serialize_der();
        let fingerprint = cert_fingerprint(&cert_der);
        Ok(Self {
            cert_der,
            key_der,
            fingerprint,
        })
    }

    pub fn from_parts(cert_der: Vec<u8>, key_der: Vec<u8>) -> Self {
        let fingerprint = cert_fingerprint(&cert_der);
        Self {
            cert_der,
            key_der,
            fingerprint,
        }
    }
}

/// SHA-256 of a DER certificate, lowercase hex.
pub fn cert_fingerprint(cert_der: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(cert_der);
    hex(&hasher.finalize())
}

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Cryptographically random bytes from the OS via ring.
pub fn random_bytes(n: usize) -> Vec<u8> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut buf = vec![0u8; n];
    let rng = SystemRandom::new();
    let _ = rng.fill(&mut buf);
    buf
}

/// A random 16-byte hex nonce.
pub fn random_nonce() -> String {
    hex(&random_bytes(16))
}

/// A random 12-byte device id.
pub fn random_device_id() -> String {
    hex(&random_bytes(12))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_signed_identity_has_a_stable_fingerprint() {
        let id = TlsIdentity::generate("makingrest-test").unwrap();
        assert_eq!(id.fingerprint.len(), 64);
        assert_eq!(id.fingerprint, cert_fingerprint(&id.cert_der));
        assert!(!id.key_der.is_empty());
        let other = TlsIdentity::generate("makingrest-test").unwrap();
        assert_ne!(id.fingerprint, other.fingerprint);
    }

    #[test]
    fn nonces_are_unique_and_hex() {
        let a = random_nonce();
        let b = random_nonce();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
