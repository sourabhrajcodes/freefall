//! Owner-token proofs between the app and the brain it started (public #958).
//!
//! A fresh random token is handed to the brain in FREEFALL_OWNER_TOKEN and
//! never crosses the socket. The app sends a fresh nonce and
//! HMAC-SHA256(token, APP_ROLE + nonce) in session.create; the brain answers
//! HMAC-SHA256(token, BRAIN_ROLE + nonce) in session.created. The two labels
//! keep one side's proof from being replayed as the other's
//! (src/freefall/server/__init__.py). Kept in memory only: never in
//! arguments, files or logs.

use std::fmt;

/// Role label the app signs with.
pub const APP_ROLE: &[u8] = b"freefall owner app\n";
/// Role label the brain signs with.
pub const BRAIN_ROLE: &[u8] = b"freefall owner brain\n";
/// The brain ignores tokens shorter than 32 chars (take_owner_token).
const MIN_TOKEN_LEN: usize = 32;
/// 32 random bytes as lowercase hex.
const TOKEN_BYTES: usize = 32;
const BLOCK: usize = 64;

/// A secret owner token. Debug never prints it, so a ClientConfig or error
/// log cannot leak it.
#[derive(Clone, PartialEq, Eq)]
pub struct OwnerToken(String);

impl OwnerToken {
    /// Wrap a token this app generated or read from the environment.
    pub fn parse(token: impl Into<String>) -> Result<Self, String> {
        let token = token.into();
        if token.len() < MIN_TOKEN_LEN {
            return Err("owner token is too short".into());
        }
        Ok(OwnerToken(token))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for OwnerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OwnerToken(<redacted>)")
    }
}

fn random_hex() -> Result<String, String> {
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes).map_err(|e| format!("no system randomness: {e}"))?;
    Ok(hex::encode(bytes))
}

/// A fresh owner token for each brain the app starts: 32 random bytes as hex,
/// from the system CSPRNG.
pub fn new_token() -> Result<OwnerToken, String> {
    Ok(OwnerToken(random_hex()?))
}

/// A fresh nonce for one session.create: 64 lowercase hex chars (32..=128
/// ASCII alphanumerics, the brain's rule for owner_nonce).
pub fn new_nonce() -> Result<String, String> {
    random_hex()
}

fn sha256(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// hex HMAC-SHA256(token, role + nonce), the same bytes the brain computes
/// (`owner_proof` in src/freefall/server/__init__.py).
pub fn owner_proof(token: &str, role: &[u8], nonce: &str) -> String {
    let mut key = [0u8; BLOCK];
    if token.len() > BLOCK {
        key[..32].copy_from_slice(&sha256(token.as_bytes()));
    } else {
        key[..token.len()].copy_from_slice(token.as_bytes());
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = Vec::with_capacity(BLOCK + role.len() + nonce.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(role);
    inner.extend_from_slice(nonce.as_bytes());
    let inner = sha256(&inner);
    let mut outer = Vec::with_capacity(BLOCK + inner.len());
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&inner);
    hex::encode(sha256(&outer))
}

/// Constant-time comparison of two proofs.
pub fn proofs_match(a: &str, b: &str) -> bool {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    if x.len() != y.len() {
        return false;
    }
    let mut diff = 0u8;
    for (p, q) in x.iter().zip(y) {
        diff |= p ^ q;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    // The same vectors as the brain (tests/test_owner_token.py) and the macOS
    // app (BrainProofTests.swift).
    fn test_token() -> String {
        format!("test-owner-token-{}", "0".repeat(32))
    }

    #[test]
    fn proofs_match_the_brains_hmac_sha256() {
        let token = test_token();
        let nonce = "a".repeat(64);
        assert_eq!(
            owner_proof(&token, APP_ROLE, &nonce),
            "1b6eb962d95494d4712c796c898066a7626264280b22d8eab4fa4b22c12e4ce3"
        );
        assert_eq!(
            owner_proof(&token, BRAIN_ROLE, &nonce),
            "02c9bd5550fe1b089e3b6ff2dc02a3ff44b893def12c493848e5d6ac654f0ec0"
        );
        // Swapping the roles never gives the same proof.
        assert_ne!(
            owner_proof(&token, APP_ROLE, &nonce),
            owner_proof(&token, BRAIN_ROLE, &nonce)
        );
    }

    #[test]
    fn keys_longer_than_the_sha256_block_are_hashed_first() {
        // HMAC keys longer than 64 bytes are replaced by their SHA-256 digest.
        let expected_long = "c4b05a7046d565dcb8be723047ed018be45b53678842b7a3aa74c05e49703a26";
        let long = "k".repeat(70);
        assert_eq!(owner_proof(&long, b"role:", "nonce-123"), expected_long);
        // A key of exactly 64 bytes is used as is (zero padded to the block).
        let block = "x".repeat(64);
        assert_eq!(
            owner_proof(&block, b"role:", "nonce-123"),
            "0ffb3c19da2e1935e9b4c119cd0e15c2eb594c2c5eb2738578c5a70c3477d89b"
        );
    }

    #[test]
    fn proofs_compare_in_constant_time() {
        assert!(proofs_match("ab", "ab"));
        assert!(!proofs_match("ab", "ac"));
        assert!(!proofs_match("ab", "abc"));
        assert!(!proofs_match("", "a"));
    }

    #[test]
    fn new_tokens_are_random_hex_and_never_printed() {
        let a = new_token().unwrap();
        let b = new_token().unwrap();
        assert_eq!(a.as_str().len(), 64);
        assert!(a.as_str().chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        let nonce = new_nonce().unwrap();
        assert_eq!(nonce.len(), 64);
        assert!(nonce.chars().all(|c| c.is_ascii_alphanumeric()));
        assert!(!format!("{a:?}").contains(a.as_str()));
        assert!(OwnerToken::parse("too-short").is_err());
        let token = test_token();
        assert_eq!(OwnerToken::parse(token.as_str()).unwrap().as_str(), token);
    }
}
