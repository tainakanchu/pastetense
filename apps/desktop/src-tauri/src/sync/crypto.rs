//! End-to-end encryption for sync.
//!
//! passphrase --Argon2id(fixed app salt)--> master (32 bytes)
//! master --HKDF-SHA256--> group_id (relay room / Drive file prefix), enc_key, room_auth
//!
//! Each op is sealed with XChaCha20-Poly1305 (random 24-byte nonce). The
//! envelope's sender and sequence number are bound as associated data so a
//! relay cannot relabel ciphertexts.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::XChaCha20Poly1305;
use hkdf::Hkdf;
use sha2::{Digest, Sha256};

use super::op::Op;
use super::transport::Envelope;

const APP_SALT: &[u8] = b"pastetense-sync-v1";
const NONCE_LEN: usize = 24;
/// Argon2id: 64 MiB, 3 passes, 1 lane. Runs once when the passphrase is entered.
const ARGON_M_KIB: u32 = 64 * 1024;
const ARGON_T: u32 = 3;
const ARGON_P: u32 = 1;
pub const MIN_PASSPHRASE_CHARS: usize = 10;

pub type Master = [u8; 32];

#[derive(Clone)]
pub struct Keys {
    /// Hex; the only stable identifier the relay / Drive sees.
    pub group_id: String,
    enc_key: [u8; 32],
    room_auth: [u8; 32],
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keys")
            .field("group_id", &self.group_id)
            .finish_non_exhaustive()
    }
}

pub fn derive_master(passphrase: &str) -> Result<Master, String> {
    let passphrase = passphrase.trim();
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(format!(
            "パスフレーズは {MIN_PASSPHRASE_CHARS} 文字以上にしてください"
        ));
    }
    let params =
        argon2::Params::new(ARGON_M_KIB, ARGON_T, ARGON_P, Some(32)).map_err(|e| e.to_string())?;
    let argon = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut out = [0u8; 32];
    argon
        .hash_password_into(passphrase.as_bytes(), APP_SALT, &mut out)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

impl Keys {
    pub fn from_master(master: &Master) -> Self {
        let hk = Hkdf::<Sha256>::new(Some(APP_SALT), master);
        let expand = |info: &[u8]| {
            let mut out = [0u8; 32];
            hk.expand(info, &mut out)
                .expect("32 bytes is a valid HKDF length");
            out
        };
        let group = expand(b"group-id");
        Self {
            group_id: hex::encode(&group[..16]),
            enc_key: expand(b"enc-key"),
            room_auth: expand(b"room-auth"),
        }
    }

    /// Short code shown in the UI so the user can check devices share a group.
    pub fn fingerprint(&self) -> String {
        let d = Sha256::digest(format!("fp:{}", self.group_id).as_bytes());
        let h = hex::encode(&d[..4]);
        format!("{}-{}", &h[..4], &h[4..])
    }

    /// Secret presented to the relay (it stores only its SHA-256).
    pub fn room_auth_hex(&self) -> String {
        hex::encode(self.room_auth)
    }

    fn aad(&self, device: &str, seq: u64) -> Vec<u8> {
        format!("pastetense/1|{}|{device}|{seq}", self.group_id).into_bytes()
    }

    pub fn seal(&self, device: &str, seq: u64, op: &Op) -> Result<Envelope, String> {
        let plain = serde_json::to_vec(op).map_err(|e| e.to_string())?;
        let cipher = XChaCha20Poly1305::new_from_slice(&self.enc_key).map_err(|e| e.to_string())?;
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
        let aad = self.aad(device, seq);
        let ct = cipher
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: &plain,
                    aad: &aad,
                },
            )
            .map_err(|_| "encrypt failed".to_string())?;
        let mut buf = Vec::with_capacity(NONCE_LEN + ct.len());
        buf.extend_from_slice(&nonce);
        buf.extend_from_slice(&ct);
        Ok(Envelope {
            d: device.to_string(),
            s: seq,
            c: B64.encode(buf),
        })
    }

    pub fn open(&self, env: &Envelope) -> Result<Op, String> {
        let buf = B64.decode(env.c.as_bytes()).map_err(|e| e.to_string())?;
        if buf.len() < NONCE_LEN + 16 {
            return Err("ciphertext too short".into());
        }
        let (nonce, ct) = buf.split_at(NONCE_LEN);
        let nonce: &[u8; NONCE_LEN] = nonce.try_into().map_err(|_| "bad nonce")?;
        let cipher = XChaCha20Poly1305::new_from_slice(&self.enc_key).map_err(|e| e.to_string())?;
        let aad = self.aad(&env.d, env.s);
        let plain = cipher
            .decrypt(nonce.into(), Payload { msg: ct, aad: &aad })
            .map_err(|_| "decrypt failed (wrong passphrase or tampered)".to_string())?;
        let op: Op = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
        op.validate()?;
        Ok(op)
    }
}

/// Where the master key (and the Google refresh token) is kept.
///
/// macOS / Windows: OS keychain / Credential Manager (`keyring` crate).
/// Other platforms (Linux is dev-only): returns `None` / `false` and the
/// caller falls back to storing it in the local SQLite file.
pub mod keystore {
    use super::Master;

    const MASTER: &str = "sync-master-key";

    #[cfg(any(target_os = "macos", windows))]
    fn entry(account: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new("dev.pastetense.desktop", account).map_err(|e| e.to_string())
    }

    /// Ok(true) if stored in the OS keychain, Ok(false) if unsupported here.
    #[cfg(any(target_os = "macos", windows))]
    pub fn save_secret(account: &str, value: &str) -> Result<bool, String> {
        entry(account)?
            .set_password(value)
            .map_err(|e| e.to_string())?;
        Ok(true)
    }

    #[cfg(any(target_os = "macos", windows))]
    pub fn load_secret(account: &str) -> Result<Option<String>, String> {
        match entry(account)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    #[cfg(any(target_os = "macos", windows))]
    pub fn delete_secret(account: &str) -> Result<(), String> {
        match entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    pub fn save_secret(_account: &str, _value: &str) -> Result<bool, String> {
        Ok(false)
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    pub fn load_secret(_account: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    pub fn delete_secret(_account: &str) -> Result<(), String> {
        Ok(())
    }

    pub fn save(master: &Master) -> Result<bool, String> {
        save_secret(MASTER, &hex::encode(master))
    }

    pub fn load() -> Result<Option<Master>, String> {
        load_secret(MASTER)?
            .map(|h| super::parse_master(&h))
            .transpose()
    }
}

pub fn parse_master(hex_key: &str) -> Result<Master, String> {
    let bytes = hex::decode(hex_key.trim()).map_err(|e| e.to_string())?;
    bytes.try_into().map_err(|_| "bad key length".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::op::tests::add;
    use crate::sync::op::Hlc;

    fn keys(p: &str) -> Keys {
        Keys::from_master(&derive_master(p).unwrap())
    }

    #[test]
    fn derivation_is_deterministic_and_separates_groups() {
        let a = keys("correct horse battery");
        let b = keys("correct horse battery");
        let c = keys("correct horse battery!");
        assert_eq!(a.group_id, b.group_id);
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert_ne!(a.group_id, c.group_id);
        assert_eq!(a.group_id.len(), 32);
        assert_ne!(a.room_auth_hex(), a.group_id);
        assert!(derive_master("short").is_err());
    }

    #[test]
    fn seal_open_roundtrip_and_tamper() {
        let k = Keys::from_master(&[7u8; 32]);
        let op = add(
            "秘密のテキスト",
            Hlc {
                wall: 1,
                counter: 0,
                device: "d1".into(),
            },
        );
        let env = k.seal("d1", 5, &op).unwrap();
        assert!(!env.c.contains("秘密"));
        assert_eq!(k.open(&env).unwrap(), op);

        // Relabeled seq / sender is rejected (bound as AAD).
        let mut relabeled = env.clone();
        relabeled.s = 6;
        assert!(k.open(&relabeled).is_err());
        let mut other_sender = env.clone();
        other_sender.d = "d2".into();
        assert!(k.open(&other_sender).is_err());

        // Wrong key.
        let other = Keys::from_master(&[8u8; 32]);
        assert!(other.open(&env).is_err());

        // Two seals of the same op differ (random nonce).
        assert_ne!(k.seal("d1", 5, &op).unwrap().c, env.c);
    }
}
