//! The six-digit short authentication string shown on both sides during pairing.
//! Both compute the same digits from the two certificate fingerprints and two nonces.

use sha2::{Digest, Sha256};

/// Computes the six-digit SAS. Inputs are ordered by role (server then client) so both
/// sides derive the same value without sorting.
pub fn code(server_fp: &str, client_fp: &str, server_nonce: &str, client_nonce: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"makingrest-pair-v1\0");
    hasher.update(server_fp.as_bytes());
    hasher.update(b"\0");
    hasher.update(client_fp.as_bytes());
    hasher.update(b"\0");
    hasher.update(server_nonce.as_bytes());
    hasher.update(b"\0");
    hasher.update(client_nonce.as_bytes());
    let digest = hasher.finalize();
    let value = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{value:06}")
}

/// Compares two codes without leaking timing beyond a constant-time loop.
pub fn code_matches(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_compute_the_same_six_digits() {
        let a = code("aa", "bb", "n1", "n2");
        let b = code("aa", "bb", "n1", "n2");
        assert_eq!(a, b);
        assert_eq!(a.len(), 6);
        assert!(a.chars().all(|c| c.is_ascii_digit()));
        assert!(code_matches(&a, &b));
        assert_ne!(a, code("aa", "cc", "n1", "n2"));
        assert_ne!(a, code("aa", "bb", "n1", "n3"));
        assert!(!code_matches(&a, "12345"));
    }
}
