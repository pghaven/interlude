//! `INTERLUDE_SECRET_KEY`: authenticated encryption for the secrets Interlude stores,
//! such as each session's Navidrome token.

use anyhow::Context;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use chacha20poly1305::{
    aead::{Aead, AeadCore, KeyInit, OsRng},
    ChaCha20Poly1305, Key, Nonce,
};

const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;

/// A 32-byte key. Its bytes never appear in `Debug` output.
pub struct SecretKey([u8; KEY_LEN]);

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretKey(..)")
    }
}

impl SecretKey {
    /// Parse standard base64 that decodes to exactly 32 bytes.
    pub fn from_env_value(raw: &str) -> anyhow::Result<Self> {
        let bytes = STANDARD
            .decode(raw.trim())
            .context("INTERLUDE_SECRET_KEY is not valid base64")?;
        let key: [u8; KEY_LEN] = bytes.try_into().map_err(|b: Vec<u8>| {
            anyhow::anyhow!(
                "INTERLUDE_SECRET_KEY must decode to {KEY_LEN} bytes, got {}",
                b.len()
            )
        })?;
        Ok(Self(key))
    }

    /// Returns a random 12-byte nonce followed by the ciphertext and tag.
    pub fn seal(&self, plaintext: &[u8]) -> Vec<u8> {
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.0));
        let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ciphertext = cipher
            .encrypt(&nonce, plaintext)
            .expect("ChaCha20Poly1305 encryption of an in-memory buffer cannot fail");
        let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ciphertext);
        out
    }

    /// Reverse of `seal`. Fails on a wrong key, tampered bytes or short input.
    pub fn open(&self, sealed: &[u8]) -> anyhow::Result<Vec<u8>> {
        if sealed.len() < NONCE_LEN {
            anyhow::bail!("sealed value is too short");
        }
        let (nonce, ciphertext) = sealed.split_at(NONCE_LEN);
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.0));
        cipher
            .decrypt(Nonce::from_slice(nonce), ciphertext)
            .map_err(|_| anyhow::anyhow!("sealed value could not be opened"))
    }

    /// A fixed all-zero key for tests.
    #[cfg(any(test, feature = "test-db"))]
    pub fn for_tests() -> Self {
        Self([0u8; KEY_LEN])
    }

    /// A second fixed key (all ones), for tests that need a key other than `for_tests`.
    #[cfg(any(test, feature = "test-db"))]
    pub fn other_for_tests() -> Self {
        Self([1u8; KEY_LEN])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(fill: u8) -> SecretKey {
        SecretKey::from_env_value(&STANDARD.encode([fill; 32])).unwrap()
    }

    #[test]
    fn seal_then_open_round_trips() {
        let k = key(1);
        let sealed = k.seal(b"token-and-salt");
        assert_ne!(&sealed[NONCE_LEN..], b"token-and-salt");
        assert_eq!(k.open(&sealed).unwrap(), b"token-and-salt");
        assert_ne!(k.seal(b"x"), k.seal(b"x"), "nonces are random");
    }

    #[test]
    fn open_fails_with_another_key() {
        let sealed = key(1).seal(b"secret");
        assert!(key(2).open(&sealed).is_err());
    }

    #[test]
    fn open_fails_on_tampered_bytes() {
        let k = key(1);
        let mut sealed = k.seal(b"secret");
        let last = sealed.len() - 1;
        sealed[last] ^= 1;
        assert!(k.open(&sealed).is_err());
    }

    #[test]
    fn open_fails_on_short_input() {
        assert!(key(1).open(&[0u8; 5]).is_err());
    }

    #[test]
    fn from_env_value_rejects_wrong_length() {
        assert!(SecretKey::from_env_value(&STANDARD.encode([0u8; 16])).is_err());
        assert!(SecretKey::from_env_value("not base64!!").is_err());
    }

    #[test]
    fn secret_key_debug_hides_bytes() {
        let k = key(7);
        assert_eq!(format!("{k:?}"), "SecretKey(..)");
    }
}
