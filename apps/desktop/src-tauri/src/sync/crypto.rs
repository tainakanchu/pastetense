//! End-to-end encryption for sync.
//!
//! Three ways to the same 32-byte master key:
//! - sync code: 256 random bits made on the first device (`format_code` /
//!   `parse_code`); master = HKDF-SHA256(salt "pastetense-sync-code-v1", secret)
//! - passphrase chosen by the user (≥ 10 characters): master = Argon2id(passphrase,
//!   fixed app salt), exactly as before 0.1.4, so passphrase groups keep working
//! - device linking (`pair.rs`): an existing device sends its code secret or
//!   its master to a new device, sealed to that device's ephemeral X25519 key
//!
//! master --HKDF-SHA256--> group_id (relay room / Drive file prefix), enc_key, room_auth
//!
//! Each op is sealed with XChaCha20-Poly1305 (random 24-byte nonce). The
//! envelope's sender and sequence number are bound as associated data so a
//! relay cannot relabel ciphertexts.
//!
//! Image blobs (opt-in image sync, Drive only) use their own keys from the
//! same master: `blob_key` seals the PNG (same AEAD, the blob id bound as
//! associated data), and the blob id is a keyed PRF of the image key, so the
//! name on Drive says nothing about the pixels to anyone without the key.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::XChaCha20Poly1305;
use hkdf::Hkdf;
use sha2::{Digest, Sha256};

use super::op::Op;
use super::transport::Envelope;

const APP_SALT: &[u8] = b"pastetense-sync-v1";
/// HKDF salt turning a sync code's secret into the master key.
const CODE_SALT: &[u8] = b"pastetense-sync-code-v1";
const NONCE_LEN: usize = 24;
/// File header of a sealed image blob.
const BLOB_MAGIC: &[u8; 7] = b"PTBLOB1";

pub type Master = [u8; 32];
/// The random secret behind a sync code.
pub type CodeSecret = [u8; 32];

// ---------------------------------------------------------------- sync code

/// `PTSC-XXXX-XXXX-…`: Crockford base32 (no padding) of the 32-byte secret
/// (52 characters) and a 4-character checksum, in groups of four.
pub const CODE_PREFIX: &str = "PTSC";
const CODE_DATA_CHARS: usize = 52;
const CODE_CHECK_CHARS: usize = 4;
pub(crate) const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A new random sync code secret (the first device of a group).
pub fn new_code_secret() -> Result<CodeSecret, String> {
    let mut s = [0u8; 32];
    getrandom::fill(&mut s).map_err(|e| e.to_string())?;
    Ok(s)
}

/// Crockford base32 of `bytes`, most significant bit first, zero-padded to a whole character.
pub(crate) fn base32(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 8 / 5 + 1);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &b in bytes {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(CROCKFORD[((acc >> bits) & 31) as usize] as char);
        }
        acc &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(CROCKFORD[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Value of one Crockford character (case-insensitive; O → 0, I / L → 1).
fn crockford_value(c: char) -> Option<u32> {
    let c = match c.to_ascii_uppercase() {
        'O' => '0',
        'I' | 'L' => '1',
        c => c,
    };
    CROCKFORD
        .iter()
        .position(|&x| x as char == c)
        .map(|v| v as u32)
}

/// First 20 bits of SHA-256 over the secret, as 4 characters: catches typos.
fn code_checksum(secret: &CodeSecret) -> String {
    let d = Sha256::digest([b"pastetense-sync-code-check|".as_slice(), secret].concat());
    base32(&d[..3])[..CODE_CHECK_CHARS].to_string()
}

/// The code shown to the user: `PTSC-` and 14 groups of four characters.
pub fn format_code(secret: &CodeSecret) -> String {
    let body = base32(secret) + &code_checksum(secret);
    let mut out = String::from(CODE_PREFIX);
    for chunk in body.as_bytes().chunks(4) {
        out.push('-');
        out.push_str(std::str::from_utf8(chunk).expect("ASCII"));
    }
    out
}

/// Reads a sync code as typed or pasted: any case, spaces / hyphens ignored,
/// `PTSC` prefix optional. The checksum must match.
pub fn parse_code(input: &str) -> Result<CodeSecret, String> {
    const BAD: &str = "同期コードの形式が違います（PTSC- で始まるコードを貼り付けてください）";
    let mut chars: Vec<char> = input
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '‐' | '−' | 'ー'))
        .collect();
    let full = CODE_DATA_CHARS + CODE_CHECK_CHARS;
    if chars.len() == full + CODE_PREFIX.len()
        && chars[..CODE_PREFIX.len()]
            .iter()
            .collect::<String>()
            .eq_ignore_ascii_case(CODE_PREFIX)
    {
        chars.drain(..CODE_PREFIX.len());
    }
    if chars.len() != full {
        return Err(BAD.into());
    }
    let values = chars
        .iter()
        .map(|&c| crockford_value(c))
        .collect::<Option<Vec<u32>>>()
        .ok_or(BAD)?;
    let mut secret = [0u8; 32];
    let (mut acc, mut bits, mut n) = (0u32, 0u32, 0usize);
    for &v in &values[..CODE_DATA_CHARS] {
        acc = (acc << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            secret[n] = (acc >> bits) as u8;
            n += 1;
            acc &= (1 << bits) - 1;
        }
    }
    let check: String = values[CODE_DATA_CHARS..]
        .iter()
        .map(|&v| CROCKFORD[v as usize] as char)
        .collect();
    // 52 characters carry 260 bits: the last 4 must be zero padding.
    if n != 32 || acc != 0 || check != code_checksum(&secret) {
        return Err("同期コードが正しくありません。打ち間違いがないか確認してください".into());
    }
    Ok(secret)
}

/// master = HKDF-SHA256(salt "pastetense-sync-code-v1", ikm = secret). The
/// secret is already 256 random bits: no slow password hash is needed.
pub fn code_master(secret: &CodeSecret) -> Master {
    let hk = Hkdf::<Sha256>::new(Some(CODE_SALT), secret);
    let mut out = [0u8; 32];
    hk.expand(b"master", &mut out)
        .expect("32 bytes is a valid HKDF length");
    out
}

/// True when `input` is meant as a sync code (starts with `PTSC` once spaces
/// and hyphens are dropped); anything else typed in the same box is a passphrase.
pub fn looks_like_code(input: &str) -> bool {
    let compact: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '‐' | '−' | 'ー'))
        .take(CODE_PREFIX.len())
        .collect();
    compact.eq_ignore_ascii_case(CODE_PREFIX)
}

pub fn parse_secret(hex_secret: &str) -> Result<CodeSecret, String> {
    let bytes = hex::decode(hex_secret.trim()).map_err(|e| e.to_string())?;
    bytes.try_into().map_err(|_| "bad code length".to_string())
}

// ---------------------------------------------------------------- keys

#[derive(Clone)]
pub struct Keys {
    /// Hex; the only stable identifier the relay / Drive sees.
    pub group_id: String,
    enc_key: [u8; 32],
    room_auth: [u8; 32],
    blob_key: [u8; 32],
    blob_id_key: [u8; 32],
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keys")
            .field("group_id", &self.group_id)
            .finish_non_exhaustive()
    }
}

/// Shortest passphrase accepted (characters, after trimming).
pub const PASSPHRASE_MIN_CHARS: usize = 10;

/// master = Argon2id(passphrase, fixed app salt): 64 MiB, 3 passes, 1 lane.
/// The same derivation as before 0.1.4, so every device that types the same
/// passphrase (old or new) lands in the same group. Slow on purpose (about a
/// second in release builds): run it off the async workers.
pub fn passphrase_master(passphrase: &str) -> Result<Master, String> {
    const ARGON_M_KIB: u32 = 64 * 1024;
    const ARGON_T: u32 = 3;
    const ARGON_P: u32 = 1;
    let passphrase = passphrase.trim();
    if passphrase.chars().count() < PASSPHRASE_MIN_CHARS {
        return Err(format!(
            "合言葉は {PASSPHRASE_MIN_CHARS} 文字以上にしてください"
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
            blob_key: expand(b"pastetense-sync-blob-v1"),
            blob_id_key: expand(b"pastetense-sync-blob-id-v1"),
        }
    }

    /// Name of an image's blob: HKDF-Expand(blob_id_key, image key), 128 bits hex.
    /// Deterministic (every device finds the same blob) but unlinkable to the
    /// pixels without the group's key.
    pub fn blob_id(&self, image_key: &str) -> String {
        let hk = Hkdf::<Sha256>::new(Some(b"blob-id"), &self.blob_id_key);
        let mut out = [0u8; 16];
        hk.expand(image_key.as_bytes(), &mut out)
            .expect("16 bytes is a valid HKDF length");
        hex::encode(out)
    }

    fn blob_aad(&self, blob_id: &str) -> Vec<u8> {
        format!("pastetense-blob/1|{}|{blob_id}", self.group_id).into_bytes()
    }

    /// `BLOB_MAGIC` + nonce + XChaCha20-Poly1305(png), bound to `blob_id`.
    pub fn seal_blob(&self, blob_id: &str, png: &[u8]) -> Result<Vec<u8>, String> {
        let cipher =
            XChaCha20Poly1305::new_from_slice(&self.blob_key).map_err(|e| e.to_string())?;
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
        let aad = self.blob_aad(blob_id);
        let ct = cipher
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: png,
                    aad: &aad,
                },
            )
            .map_err(|_| "encrypt failed".to_string())?;
        let mut out = Vec::with_capacity(BLOB_MAGIC.len() + NONCE_LEN + ct.len());
        out.extend_from_slice(BLOB_MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn open_blob(&self, blob_id: &str, sealed: &[u8]) -> Result<Vec<u8>, String> {
        let rest = sealed
            .strip_prefix(BLOB_MAGIC.as_slice())
            .ok_or("not an image blob")?;
        if rest.len() < NONCE_LEN + 16 {
            return Err("blob too short".into());
        }
        let (nonce, ct) = rest.split_at(NONCE_LEN);
        let nonce: &[u8; NONCE_LEN] = nonce.try_into().map_err(|_| "bad nonce")?;
        let cipher =
            XChaCha20Poly1305::new_from_slice(&self.blob_key).map_err(|e| e.to_string())?;
        let aad = self.blob_aad(blob_id);
        cipher
            .decrypt(nonce.into(), Payload { msg: ct, aad: &aad })
            .map_err(|_| "blob decrypt failed (wrong key or tampered)".to_string())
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
            .map_err(|_| "decrypt failed (wrong key or tampered)".to_string())?;
        let op: Op = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
        op.validate()?;
        Ok(op)
    }
}

/// Where the sync secret (and the Google refresh token) is kept.
///
/// macOS / Windows: OS keychain / Credential Manager (`keyring` crate).
/// Other platforms (Linux is dev-only): returns `None` / `false` and the
/// caller falls back to storing it in the local SQLite file.
pub mod keystore {
    /// A master key (hex): derived from a passphrase, or received by device
    /// linking from a device that uses one.
    pub const MASTER: &str = "sync-master-key";
    /// The sync code's secret (hex): kept so the code can be shown again.
    pub const CODE: &str = "sync-code-secret";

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

    /// The sync engine's view of the keychain (a fake one in tests).
    pub trait SecretStore: Send + Sync {
        /// Ok(true) if stored, Ok(false) if there is no keychain here.
        fn save(&self, account: &str, value: &str) -> Result<bool, String>;
        fn load(&self, account: &str) -> Result<Option<String>, String>;
        fn delete(&self, account: &str) -> Result<(), String>;
    }

    /// The OS keychain (`save_secret` & co.).
    pub struct OsKeychain;

    impl SecretStore for OsKeychain {
        fn save(&self, account: &str, value: &str) -> Result<bool, String> {
            save_secret(account, value)
        }
        fn load(&self, account: &str) -> Result<Option<String>, String> {
            load_secret(account)
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            delete_secret(account)
        }
    }

    /// No keychain at all (as on Linux): callers fall back to the DB.
    #[cfg(test)]
    pub struct NoKeychain;

    #[cfg(test)]
    impl SecretStore for NoKeychain {
        fn save(&self, _account: &str, _value: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn load(&self, _account: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn delete(&self, _account: &str) -> Result<(), String> {
            Ok(())
        }
    }

    /// An in-memory keychain for tests (one per simulated device).
    #[cfg(test)]
    #[derive(Default)]
    pub struct MemKeychain(pub std::sync::Mutex<std::collections::HashMap<String, String>>);

    #[cfg(test)]
    impl SecretStore for MemKeychain {
        fn save(&self, account: &str, value: &str) -> Result<bool, String> {
            crate::state::lock(&self.0).insert(account.into(), value.into());
            Ok(true)
        }
        fn load(&self, account: &str) -> Result<Option<String>, String> {
            Ok(crate::state::lock(&self.0).get(account).cloned())
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            crate::state::lock(&self.0).remove(account);
            Ok(())
        }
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
        Keys::from_master(&passphrase_master(p).unwrap())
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
        assert!(passphrase_master("short").is_err());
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

    #[test]
    fn blob_ids_and_sealing() {
        let k = Keys::from_master(&[7u8; 32]);
        let key = "00112233445566778899aabbccddeeff";
        let id = k.blob_id(key);
        assert_eq!(id.len(), 32);
        assert_eq!(id, k.blob_id(key), "deterministic");
        assert_ne!(id, k.blob_id("ffeeddccbbaa99887766554433221100"));
        assert!(!id.contains(&key[..8]), "not the image key");
        let other = Keys::from_master(&[8u8; 32]);
        assert_ne!(id, other.blob_id(key), "group-specific");

        let png = b"\x89PNG fake pixels".to_vec();
        let sealed = k.seal_blob(&id, &png).unwrap();
        assert!(!sealed.windows(5).any(|w| w == b"fake "));
        assert_eq!(k.open_blob(&id, &sealed).unwrap(), png);
        // Wrong blob id (swapped file), wrong key, flipped bit, truncation.
        assert!(k.open_blob(&k.blob_id("x"), &sealed).is_err());
        assert!(other.open_blob(&id, &sealed).is_err());
        let mut flipped = sealed.clone();
        *flipped.last_mut().unwrap() ^= 1;
        assert!(k.open_blob(&id, &flipped).is_err());
        assert!(k.open_blob(&id, &sealed[..20]).is_err());
        assert!(k.open_blob(&id, b"PNG").is_err());
    }

    // ------------------------------------------------------------ sync code

    fn secret(seed: u8) -> CodeSecret {
        let mut s = [0u8; 32];
        for (i, b) in s.iter_mut().enumerate() {
            *b = seed.wrapping_mul(31).wrapping_add(i as u8 * 7);
        }
        s
    }

    #[test]
    fn code_format_roundtrip() {
        for seed in [0u8, 1, 2, 77, 255] {
            let s = secret(seed);
            let code = format_code(&s);
            assert!(code.starts_with("PTSC-"), "{code}");
            let groups: Vec<&str> = code.split('-').collect();
            assert_eq!(groups.len(), 15, "{code}");
            assert!(groups[1..].iter().all(|g| g.len() == 4), "{code}");
            assert!(code.bytes().all(|b| b == b'-' || CROCKFORD.contains(&b)));
            assert_eq!(parse_code(&code).unwrap(), s);
        }
        let all_ff = [0xffu8; 32];
        assert_eq!(parse_code(&format_code(&all_ff)).unwrap(), all_ff);
        let fresh = new_code_secret().unwrap();
        assert_ne!(fresh, new_code_secret().unwrap());
        assert_eq!(parse_code(&format_code(&fresh)).unwrap(), fresh);
    }

    #[test]
    fn code_parsing_is_forgiving_about_layout() {
        let s = secret(9);
        let code = format_code(&s);
        let bare = code.replace('-', "");
        assert_eq!(parse_code(&code.to_lowercase()).unwrap(), s);
        assert_eq!(parse_code(&bare).unwrap(), s, "no hyphens");
        assert_eq!(parse_code(&bare[4..]).unwrap(), s, "no prefix");
        assert_eq!(
            parse_code(&format!("  {}\n", code.replace('-', " "))).unwrap(),
            s,
            "spaces and a newline from a paste"
        );
        // Look-alikes: O for 0, I / L for 1.
        let lookalike = code[5..].replace('0', "O").replace('1', "l");
        assert_eq!(parse_code(&lookalike).unwrap(), s);
    }

    #[test]
    fn code_typos_are_caught() {
        let s = secret(42);
        let code = format_code(&s);
        let chars: Vec<char> = code.chars().collect();
        let mut caught = 0;
        let mut tried = 0;
        for i in 5..chars.len() {
            if chars[i] == '-' {
                continue;
            }
            for &c in CROCKFORD.iter() {
                let c = c as char;
                if c == chars[i] {
                    continue;
                }
                let mut typo = chars.clone();
                typo[i] = c;
                tried += 1;
                if parse_code(&typo.iter().collect::<String>()).is_err() {
                    caught += 1;
                }
            }
        }
        // 20-bit checksum: a single wrong character slips through about once in a million.
        assert_eq!(caught, tried, "every single-character typo is rejected");
        // Swapped neighbours, a dropped or an extra character, the wrong alphabet.
        let mut swapped = chars.clone();
        let (a, b) = (6, 7);
        if swapped[a] != swapped[b] {
            swapped.swap(a, b);
            assert!(parse_code(&swapped.iter().collect::<String>()).is_err());
        }
        assert!(parse_code(&code[..code.len() - 1]).is_err());
        assert!(parse_code(&format!("{code}7")).is_err());
        assert!(parse_code(&format!("{}U{}", &code[..8], &code[9..])).is_err());
        assert!(parse_code("").is_err());
        assert!(parse_code("correct horse battery staple").is_err());
    }

    #[test]
    fn code_derivation_is_deterministic_and_separate_from_passphrases() {
        let s = secret(5);
        let a = Keys::from_master(&code_master(&s));
        let b = Keys::from_master(&code_master(&parse_code(&format_code(&s)).unwrap()));
        assert_eq!(a.group_id, b.group_id);
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert_ne!(
            a.group_id,
            Keys::from_master(&code_master(&secret(6))).group_id
        );
        // The secret is not the master, and a code never lands in a passphrase's group,
        // not even when its text is typed as one.
        assert_ne!(code_master(&s), s);
        assert_ne!(a.group_id, Keys::from_master(&s).group_id);
        let as_passphrase = keys(&format_code(&s));
        assert_ne!(a.group_id, as_passphrase.group_id);
        let hex_passphrase = keys(&hex::encode(s));
        assert_ne!(a.group_id, hex_passphrase.group_id);
        assert_eq!(parse_secret(&hex::encode(s)).unwrap(), s);
    }

    #[test]
    fn codes_and_passphrases_are_told_apart() {
        let code = format_code(&secret(3));
        assert!(looks_like_code(&code));
        assert!(looks_like_code(&code.to_lowercase()));
        assert!(looks_like_code(&format!(" {}", code.replace('-', " "))));
        // A mistyped code is still a code (its checksum then fails), not a passphrase.
        assert!(looks_like_code("PTSC-0000-1111"));
        assert!(!looks_like_code("correct horse battery"));
        assert!(!looks_like_code("PTS"));
        assert!(!looks_like_code("合言葉はひらけごま"));
    }
}
