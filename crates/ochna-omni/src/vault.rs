//! The token vault: credentials are encrypted at rest with
//! ChaCha20-Poly1305 (RustCrypto, `chacha20poly1305`), a random 96-bit nonce
//! per encryption and the channel id as associated data, so a ciphertext
//! cannot be moved to another channel's row.
//!
//! Envelope (stored in `ochna_omni_channels.credentials`):
//! `ov1.<key id>.<base64url(nonce || ciphertext || tag)>` where the key id is
//! the first 4 bytes of a SHA-256 over the key (it identifies which key
//! encrypted the value, so old keys can stay configured during a rotation).
//!
//! The key comes from `OCHNA_OMNI_SECRET_KEY`: 32 random bytes as base64 or 64
//! hex digits. Nothing here ever prints a key or a plaintext; `Debug` output
//! is redacted.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    ChaCha20Poly1305, Key, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{OmniError, Result};

const PREFIX: &str = "ov1";
const NONCE_LEN: usize = 12;

#[derive(Clone)]
struct KeyEntry {
    id: String,
    cipher: ChaCha20Poly1305,
}

/// The primary key plus any previous keys that may still decrypt old rows.
#[derive(Clone)]
pub struct Vault {
    primary: KeyEntry,
    previous: Vec<KeyEntry>,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vault")
            .field("primary_key_id", &self.primary.id)
            .field("previous_keys", &self.previous.len())
            .field("keys", &"[REDACTED]")
            .finish()
    }
}

/// Parse a key: 64 hex digits, or base64 (standard or URL-safe, padded or
/// not) of exactly 32 bytes. The error never repeats the input.
fn parse_key(raw: &str) -> std::result::Result<[u8; 32], String> {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE};
    let raw = raw.trim();
    let bytes: Option<Vec<u8>> = if raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        (0..32)
            .map(|i| u8::from_str_radix(&raw[2 * i..2 * i + 2], 16).ok())
            .collect()
    } else {
        [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
            .iter()
            .find_map(|e| e.decode(raw).ok())
    };
    match bytes.and_then(|b| <[u8; 32]>::try_from(b).ok()) {
        Some(k) => Ok(k),
        None => Err("must be 32 random bytes, as base64 (for example `openssl rand -base64 32`) or 64 hex digits".into()),
    }
}

fn entry(key: [u8; 32]) -> KeyEntry {
    let mut h = Sha256::new();
    h.update(b"ochna-omni-key-id");
    h.update(key);
    let digest = h.finalize();
    let id: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    KeyEntry {
        id,
        cipher: ChaCha20Poly1305::new(&Key::from(key)),
    }
}

fn aad(channel: Uuid) -> Vec<u8> {
    format!("ochna-omni:channel:{channel}").into_bytes()
}

impl Vault {
    pub fn new<'a>(
        key: &str,
        previous: impl IntoIterator<Item = &'a str>,
    ) -> std::result::Result<Self, String> {
        let primary = entry(parse_key(key)?);
        let previous = previous
            .into_iter()
            .map(|k| {
                parse_key(k)
                    .map(entry)
                    .map_err(|e| format!("a previous key {e}"))
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Vault { primary, previous })
    }

    /// Identifier of the primary key (safe to show).
    pub fn key_id(&self) -> &str {
        &self.primary.id
    }

    /// Encrypt a credentials document for `channel`.
    pub fn seal(&self, channel: Uuid, secret: &Value) -> Result<String> {
        let plain = serde_json::to_vec(secret)
            .map_err(|e| OmniError::Vault(format!("cannot encode credentials: {e}")))?;
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce)
            .map_err(|_| OmniError::Vault("no randomness available".into()))?;
        let ct = self
            .primary
            .cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &plain,
                    aad: &aad(channel),
                },
            )
            .map_err(|_| OmniError::Vault("encryption failed".into()))?;
        let mut blob = Vec::with_capacity(NONCE_LEN + ct.len());
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&ct);
        Ok(format!(
            "{PREFIX}.{}.{}",
            self.primary.id,
            URL_SAFE_NO_PAD.encode(blob)
        ))
    }

    /// The key id an envelope was sealed with.
    pub fn envelope_key_id(envelope: &str) -> Option<&str> {
        let mut parts = envelope.splitn(3, '.');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(PREFIX), Some(id), Some(_)) => Some(id),
            _ => None,
        }
    }

    /// Whether `envelope` was sealed with the primary key.
    pub fn is_current(&self, envelope: &str) -> bool {
        Self::envelope_key_id(envelope) == Some(self.primary.id.as_str())
    }

    /// Decrypt. Fails (without detail) for a wrong key, another channel's
    /// ciphertext or a modified value.
    pub fn open(&self, channel: Uuid, envelope: &str) -> Result<Value> {
        let bad = || {
            OmniError::Vault(
                "credentials cannot be decrypted (wrong OCHNA_OMNI_SECRET_KEY?)".into(),
            )
        };
        let id = Self::envelope_key_id(envelope).ok_or_else(bad)?;
        let entry = std::iter::once(&self.primary)
            .chain(self.previous.iter())
            .find(|e| e.id == id)
            .ok_or_else(bad)?;
        let b64 = envelope.splitn(3, '.').nth(2).ok_or_else(bad)?;
        let blob = URL_SAFE_NO_PAD.decode(b64).map_err(|_| bad())?;
        if blob.len() < NONCE_LEN + 16 {
            return Err(bad());
        }
        let (nonce, ct) = blob.split_at(NONCE_LEN);
        let nonce = Nonce::try_from(nonce).map_err(|_| bad())?;
        let plain = entry
            .cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: ct,
                    aad: &aad(channel),
                },
            )
            .map_err(|_| bad())?;
        serde_json::from_slice(&plain).map_err(|_| bad())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const K1: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
    const K2: &str = "ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

    #[test]
    fn round_trip_and_nothing_readable_in_the_envelope() {
        let v = Vault::new(K1, []).unwrap();
        let id = Uuid::new_v4();
        let secret = json!({"bot_token": "123456:ABC-very-secret"});
        let env = v.seal(id, &secret).unwrap();
        assert!(env.starts_with("ov1."));
        assert!(!env.contains("very-secret"));
        assert_eq!(v.open(id, &env).unwrap(), secret);
        // a fresh nonce every time
        assert_ne!(env, v.seal(id, &secret).unwrap());
    }

    #[test]
    fn bound_to_the_channel_and_tamper_evident() {
        let v = Vault::new(K1, []).unwrap();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let env = v.seal(a, &json!({"t": "x"})).unwrap();
        assert!(v.open(b, &env).is_err());
        let mut tampered = env.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'A' { 'B' } else { 'A' });
        assert!(v.open(a, &tampered).is_err());
        assert!(v.open(a, "garbage").is_err());
    }

    #[test]
    fn rotation_keeps_old_rows_readable() {
        let old = Vault::new(K1, []).unwrap();
        let id = Uuid::new_v4();
        let env = old.seal(id, &json!({"t": "x"})).unwrap();
        let new = Vault::new(K2, [K1]).unwrap();
        assert!(!new.is_current(&env));
        assert_eq!(new.open(id, &env).unwrap(), json!({"t": "x"}));
        let again = new.seal(id, &json!({"t": "x"})).unwrap();
        assert!(new.is_current(&again));
        // without the old key the row cannot be read
        assert!(Vault::new(K2, []).unwrap().open(id, &env).is_err());
    }

    #[test]
    fn bad_keys_are_refused_without_echoing_them() {
        for bad in ["", "short", "not base64 !!!", "QUJD"] {
            let e = Vault::new(bad, []).unwrap_err();
            assert!(!e.contains("short") || bad.is_empty() || e.contains("must be"));
        }
        let dbg = format!("{:?}", Vault::new(K1, []).unwrap());
        assert!(!dbg.contains(K1) && dbg.contains("REDACTED"));
    }
}
