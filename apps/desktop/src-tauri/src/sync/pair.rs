//! Device linking: a new device joins the sync group by being approved on a
//! device that already syncs, through the shared Drive `appDataFolder` (both
//! devices are signed in to the same Google account). The group's secret
//! never appears on Drive in the clear.
//!
//! 1. New device: ephemeral X25519 key pair (memory only, wiped on drop),
//!    uploads `v1.pair.req.<req_id>` (appProperties `t=pairreq`, `v=1`,
//!    `r=<req_id>`, `c=<created ms>`) holding `{v, req_id, pubkey,
//!    device_label, created_at}`; then looks for an answer every 3 s, for at
//!    most 10 minutes.
//! 2. Existing device: lists `t=pairreq` (on a hint from its Drive changes
//!    feed, when the panel opens, and every few seconds while one is shown)
//!    and asks the user. Nothing is ever approved automatically.
//! 3. Approve: a fresh ephemeral key pair, shared = X25519(old, pub_new),
//!    key = HKDF-SHA256(salt = req_id‖pub_new‖pub_old, ikm = shared,
//!    info "pastetense-pair-v1"); XChaCha20-Poly1305 (AAD = req_id‖pub_new‖pub_old)
//!    seals `{kind: "code" | "master", secret, fp}`, uploaded as
//!    `v1.pair.resp.<req_id>` (`t=pairresp`) with `{v, req_id, pubkey: pub_old,
//!    nonce, ct}`. Reject: the request file is deleted.
//! 4. New device: opens the answer, checks the group fingerprint of the
//!    secret against `fp`, stores the secret like an entered code / passphrase
//!    key, deletes the request and the answer.
//!
//! Requests are not authenticated: anyone who can write to this Google
//! account's app folder can ask. Hence the explicit approval, and the check
//! code (`check_code`, a hash of req_id‖pub_new) both screens show: if the
//! storage swapped the public key, the codes differ.
//!
//! Files older than 10 minutes (+1 minute of clock slack) are deleted by any
//! device that looks; the Drive wipe deletes them with everything else.

use std::collections::HashSet;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload as AeadPayload};
use chacha20poly1305::XChaCha20Poly1305;
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{EphemeralSecret, PublicKey, ReusableSecret};
use zeroize::Zeroizing;

use super::crypto::{self, Keys};
use super::gdrive::{DriveApi, DriveError, FileMeta};

/// How long a request stays valid.
pub const TTL_MS: i64 = 10 * 60 * 1000;
/// Extra time before anyone else deletes an old file (clocks differ a little).
const CLEANUP_SLACK_MS: i64 = 60 * 1000;
/// A request dated this far in the future is ignored (a wrong clock).
const FUTURE_SLACK_MS: i64 = 5 * 60 * 1000;
/// Requests offered to the user at once (newest first).
pub const MAX_SHOWN: usize = 3;
pub const REQ_TYPE: &str = "pairreq";
pub const RESP_TYPE: &str = "pairresp";
const HKDF_INFO: &[u8] = b"pastetense-pair-v1";
const SAS_DOMAIN: &[u8] = b"pastetense-pair-sas-v1|";
const LABEL_MAX_CHARS: usize = 32;
/// Request / response files are tiny; anything larger is not ours.
const MAX_FILE_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// New device: how often it looks for the answer.
    pub join_poll: Duration,
    /// Existing device: how often it re-lists while a request is shown.
    pub inbox_poll: Duration,
    /// Existing device: fallback re-list when nothing is pending.
    pub inbox_idle: Duration,
    /// New device: how long it waits for approval.
    pub join_ttl: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            join_poll: Duration::from_secs(3),
            inbox_poll: Duration::from_secs(3),
            inbox_idle: Duration::from_secs(60),
            join_ttl: Duration::from_millis(TTL_MS as u64),
        }
    }
}

pub fn req_name(req_id: &str) -> String {
    format!("v1.pair.req.{req_id}")
}

pub fn resp_name(req_id: &str) -> String {
    format!("v1.pair.resp.{req_id}")
}

fn is_req_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn prop<'a>(m: &'a FileMeta, key: &str) -> Option<&'a str> {
    m.props.get(key).map(String::as_str)
}

fn is_type(m: &FileMeta, t: &str) -> bool {
    prop(m, "t") == Some(t) && prop(m, "v") == Some("1")
}

fn created(m: &FileMeta) -> Option<i64> {
    prop(m, "c")?.parse().ok()
}

fn file_props(t: &str, req_id: &str, created_at: i64) -> Vec<(&'static str, String)> {
    let t: &'static str = if t == REQ_TYPE { REQ_TYPE } else { RESP_TYPE };
    vec![
        ("t", t.to_string()),
        ("v", "1".to_string()),
        ("r", req_id.to_string()),
        ("c", created_at.to_string()),
    ]
}

/// The short check code shown on both screens: SHA-256 over req_id‖pub_new,
/// first 30 bits as six Crockford base32 characters, `XXX-XXX`.
pub fn check_code(req_id: &[u8; 16], pub_new: &[u8; 32]) -> String {
    let d = Sha256::digest([SAS_DOMAIN, req_id.as_slice(), pub_new.as_slice()].concat());
    let s = crypto::base32(&d[..4]);
    format!("{}-{}", &s[..3], &s[3..6])
}

/// A device name another device may show: printable, short, no control or
/// layout characters (it comes from an unauthenticated file).
pub fn sanitize_label(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'))
        .collect();
    let trimmed = cleaned.trim();
    let mut out: String = trimmed.chars().take(LABEL_MAX_CHARS).collect();
    if trimmed.chars().count() > LABEL_MAX_CHARS {
        out.push('…');
    }
    out
}

/// This device's name for the request: the host name (without `.local`),
/// else the OS.
pub fn device_label() -> String {
    let host = host_name().unwrap_or_default();
    let host = host.trim();
    let host = host.strip_suffix(".local").unwrap_or(host);
    let label = sanitize_label(host);
    if !label.is_empty() {
        return label;
    }
    match std::env::consts::OS {
        "macos" => "Mac",
        "windows" => "Windows PC",
        _ => "Linux",
    }
    .to_string()
}

#[cfg(target_os = "macos")]
fn host_name() -> Option<String> {
    let info = objc2_foundation::NSProcessInfo::processInfo();
    Some(info.hostName().to_string())
}

#[cfg(windows)]
fn host_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn host_name() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname").ok()
}

// ---------------------------------------------------------------- what is sent

/// What a device holds and hands over: a sync code's secret, or a master key
/// (devices using a passphrase).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretKind {
    Code,
    Master,
}

impl SecretKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Master => "master",
        }
    }

    /// The keys a secret of this kind stands for.
    pub fn keys(self, secret: &[u8; 32]) -> Keys {
        match self {
            Self::Code => Keys::from_master(&crypto::code_master(secret)),
            Self::Master => Keys::from_master(secret),
        }
    }
}

pub struct Secret {
    pub kind: SecretKind,
    pub secret: Zeroizing<[u8; 32]>,
    /// Group fingerprint the secret must lead to.
    pub fingerprint: String,
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secret")
            .field("kind", &self.kind)
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct SecretOut<'a> {
    kind: &'a str,
    secret: &'a str,
    fp: &'a str,
}

#[derive(Deserialize)]
struct SecretIn {
    kind: String,
    secret: String,
    fp: String,
}

#[derive(Serialize, Deserialize)]
struct RequestJson {
    v: u32,
    req_id: String,
    pubkey: String,
    device_label: String,
    created_at: i64,
}

#[derive(Serialize, Deserialize)]
struct ResponseJson {
    v: u32,
    req_id: String,
    pubkey: String,
    nonce: String,
    ct: String,
}

/// A request as read by an existing device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub req_id: [u8; 16],
    pub pubkey: [u8; 32],
    pub label: String,
    pub created_at: i64,
}

impl Request {
    pub fn req_hex(&self) -> String {
        hex::encode(self.req_id)
    }

    pub fn check_code(&self) -> String {
        check_code(&self.req_id, &self.pubkey)
    }

    /// Reads a request file; `req_hex` is the id its appProperties name.
    pub fn parse(bytes: &[u8], req_hex: &str) -> Result<Self, String> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err("request too large".into());
        }
        let j: RequestJson = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if j.v != 1 || j.req_id != req_hex || !is_req_id(&j.req_id) {
            return Err("not a v1 request for this id".into());
        }
        let req_id: [u8; 16] = hex::decode(&j.req_id)
            .map_err(|e| e.to_string())?
            .try_into()
            .map_err(|_| "bad request id")?;
        let pubkey: [u8; 32] = B64
            .decode(j.pubkey.as_bytes())
            .map_err(|e| e.to_string())?
            .try_into()
            .map_err(|_| "bad public key")?;
        let label = sanitize_label(&j.device_label);
        Ok(Self {
            req_id,
            pubkey,
            label: if label.is_empty() {
                "名前のない端末".into()
            } else {
                label
            },
            created_at: j.created_at,
        })
    }

    /// Seal `secret` to the requesting device (a fresh ephemeral key pair on
    /// this side). Returns the response file's body.
    pub fn seal(&self, secret: &Secret) -> Result<Vec<u8>, String> {
        let ours = EphemeralSecret::random();
        let pub_old = PublicKey::from(&ours).to_bytes();
        let shared = ours.diffie_hellman(&PublicKey::from(self.pubkey));
        if !shared.was_contributory() {
            return Err("bad public key".into());
        }
        let key = derive_key(&self.req_id, &self.pubkey, &pub_old, shared.as_bytes());
        drop(shared);
        let encoded = Zeroizing::new(B64.encode(*secret.secret));
        let plain = Zeroizing::new(
            serde_json::to_vec(&SecretOut {
                kind: secret.kind.as_str(),
                secret: &encoded,
                fp: &secret.fingerprint,
            })
            .map_err(|e| e.to_string())?,
        );
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
        let cipher =
            XChaCha20Poly1305::new_from_slice(key.as_slice()).map_err(|e| e.to_string())?;
        let aad = aad(&self.req_id, &self.pubkey, &pub_old);
        let ct = cipher
            .encrypt(
                (&nonce).into(),
                AeadPayload {
                    msg: &plain,
                    aad: &aad,
                },
            )
            .map_err(|_| "encrypt failed".to_string())?;
        serde_json::to_vec(&ResponseJson {
            v: 1,
            req_id: self.req_hex(),
            pubkey: B64.encode(pub_old),
            nonce: B64.encode(nonce),
            ct: B64.encode(ct),
        })
        .map_err(|e| e.to_string())
    }
}

fn aad(req_id: &[u8; 16], pub_new: &[u8; 32], pub_old: &[u8; 32]) -> Vec<u8> {
    [req_id.as_slice(), pub_new, pub_old].concat()
}

fn derive_key(
    req_id: &[u8; 16],
    pub_new: &[u8; 32],
    pub_old: &[u8; 32],
    shared: &[u8; 32],
) -> Zeroizing<[u8; 32]> {
    let salt = aad(req_id, pub_new, pub_old);
    let hk = Hkdf::<Sha256>::new(Some(&salt), shared);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(HKDF_INFO, out.as_mut_slice())
        .expect("32 bytes is a valid HKDF length");
    out
}

/// The new device's side: its request id and ephemeral key (memory only;
/// wiped when dropped).
pub struct Joiner {
    req_id: [u8; 16],
    secret: ReusableSecret,
    public: [u8; 32],
}

impl Joiner {
    pub fn new() -> Result<Self, String> {
        let mut req_id = [0u8; 16];
        getrandom::fill(&mut req_id).map_err(|e| e.to_string())?;
        let secret = ReusableSecret::random();
        let public = PublicKey::from(&secret).to_bytes();
        Ok(Self {
            req_id,
            secret,
            public,
        })
    }

    pub fn req_hex(&self) -> String {
        hex::encode(self.req_id)
    }

    pub fn check_code(&self) -> String {
        check_code(&self.req_id, &self.public)
    }

    pub fn request_body(&self, label: &str, created_at: i64) -> Vec<u8> {
        serde_json::to_vec(&RequestJson {
            v: 1,
            req_id: self.req_hex(),
            pubkey: B64.encode(self.public),
            device_label: sanitize_label(label),
            created_at,
        })
        .expect("plain JSON")
    }

    /// Opens an answer. Fails on anything not sealed for this request and
    /// key, and on a secret that does not lead to the fingerprint it names.
    pub fn open(&self, bytes: &[u8]) -> Result<Secret, String> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err("response too large".into());
        }
        let j: ResponseJson = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if j.v != 1 || j.req_id != self.req_hex() {
            return Err("response for another request".into());
        }
        let b64 = |s: &str| B64.decode(s.as_bytes()).map_err(|e| e.to_string());
        let pub_old: [u8; 32] = b64(&j.pubkey)?.try_into().map_err(|_| "bad public key")?;
        let nonce: [u8; 24] = b64(&j.nonce)?.try_into().map_err(|_| "bad nonce")?;
        let ct = b64(&j.ct)?;
        let shared = self.secret.diffie_hellman(&PublicKey::from(pub_old));
        if !shared.was_contributory() {
            return Err("bad public key".into());
        }
        let key = derive_key(&self.req_id, &self.public, &pub_old, shared.as_bytes());
        drop(shared);
        let cipher =
            XChaCha20Poly1305::new_from_slice(key.as_slice()).map_err(|e| e.to_string())?;
        let aad = aad(&self.req_id, &self.public, &pub_old);
        let plain = Zeroizing::new(
            cipher
                .decrypt(
                    (&nonce).into(),
                    AeadPayload {
                        msg: &ct,
                        aad: &aad,
                    },
                )
                .map_err(|_| {
                    "response does not open (tampered or not for this device)".to_string()
                })?,
        );
        let j: SecretIn = serde_json::from_slice(&plain).map_err(|_| "bad payload")?;
        let j_secret = Zeroizing::new(j.secret);
        let kind = match j.kind.as_str() {
            "code" => SecretKind::Code,
            "master" => SecretKind::Master,
            _ => return Err("unknown secret kind".into()),
        };
        let bytes = Zeroizing::new(B64.decode(j_secret.as_bytes()).map_err(|_| "bad payload")?);
        let mut secret = Zeroizing::new([0u8; 32]);
        if bytes.len() != 32 {
            return Err("bad secret length".into());
        }
        secret.copy_from_slice(&bytes);
        if kind.keys(&secret).fingerprint() != j.fp {
            return Err("the secret does not match its group".into());
        }
        Ok(Secret {
            kind,
            secret,
            fingerprint: j.fp,
        })
    }
}

// ---------------------------------------------------------------- Drive side

fn gone_ok(r: Result<(), DriveError>) -> Result<(), String> {
    match r {
        Ok(()) | Err(DriveError::NotFound) => Ok(()),
        Err(e) => Err(drive_message(e)),
    }
}

fn drive_message(e: DriveError) -> String {
    match e {
        DriveError::NotFound => "Drive: ファイルが見つかりません".into(),
        DriveError::Auth => super::gdrive::LOGIN_REQUIRED.into(),
        DriveError::Other(e) => e,
    }
}

/// Upload the new device's request. Returns the file id.
pub async fn post_request<A: DriveApi>(
    api: &A,
    joiner: &Joiner,
    label: &str,
    now: i64,
) -> Result<String, String> {
    let req = joiner.req_hex();
    api.create(
        &req_name(&req),
        &file_props(REQ_TYPE, &req, now),
        joiner.request_body(label, now),
    )
    .await
    .map_err(drive_message)
}

/// Upload the sealed answer to a request.
pub async fn post_response<A: DriveApi>(
    api: &A,
    req: &Request,
    secret: &Secret,
    now: i64,
) -> Result<(), String> {
    let body = req.seal(secret)?;
    let id = req.req_hex();
    api.create(&resp_name(&id), &file_props(RESP_TYPE, &id, now), body)
        .await
        .map(|_| ())
        .map_err(drive_message)
}

/// Delete every pairing file of one request (request and answers).
pub async fn delete_all<A: DriveApi>(api: &A, req_hex: &str) -> Result<(), String> {
    let files = api.list("r", req_hex).await.map_err(drive_message)?;
    for f in files
        .iter()
        .filter(|f| is_type(f, REQ_TYPE) || is_type(f, RESP_TYPE))
    {
        gone_ok(api.delete(&f.id).await)?;
    }
    Ok(())
}

pub async fn delete_file<A: DriveApi>(api: &A, id: &str) -> Result<(), String> {
    gone_ok(api.delete(id).await)
}

/// What the new device found when it looked.
pub enum JoinPoll {
    /// Still waiting (no answer yet). `bad`: answers that did not open.
    Waiting {
        bad: usize,
    },
    /// The request is gone without an answer: rejected (or cleaned up).
    Gone,
    Answered(Secret),
}

/// One look for the answer to `joiner`'s request. Answers that do not open
/// (tampered, meant for another request) are ignored and remembered in `bad_ids`.
pub async fn poll_answer<A: DriveApi>(
    api: &A,
    joiner: &Joiner,
    bad_ids: &mut HashSet<String>,
) -> Result<JoinPoll, String> {
    let req = joiner.req_hex();
    let files = api.list("r", &req).await.map_err(drive_message)?;
    let mut present = false;
    for f in &files {
        if prop(f, "r") != Some(req.as_str()) {
            continue;
        }
        if is_type(f, REQ_TYPE) {
            present = true;
        } else if is_type(f, RESP_TYPE) && !bad_ids.contains(&f.id) {
            match api.download(&f.id).await {
                Ok(bytes) => match joiner.open(&bytes) {
                    Ok(secret) => return Ok(JoinPoll::Answered(secret)),
                    Err(_) => {
                        bad_ids.insert(f.id.clone());
                    }
                },
                Err(DriveError::NotFound) => {}
                Err(e) => return Err(drive_message(e)),
            }
        }
    }
    if present {
        Ok(JoinPoll::Waiting { bad: bad_ids.len() })
    } else {
        Ok(JoinPoll::Gone)
    }
}

/// A request shown to the user on an existing device.
#[derive(Debug, Clone)]
pub struct Pending {
    pub file_id: String,
    pub request: Request,
}

/// The existing device's view of the requests, rebuilt by `scan`.
#[derive(Debug, Default)]
pub struct Inbox {
    pub pending: Vec<Pending>,
    /// Answered or rejected here: not offered again.
    pub handled: HashSet<String>,
    /// This device's own request (while it is joining another group).
    pub own: Option<String>,
    /// Request files that did not parse (not downloaded again).
    pub bad_files: HashSet<String>,
}

/// List the pairing files, delete old ones, and return the requests to offer
/// (newest first, at most `MAX_SHOWN`). A request that already has an answer
/// is still offered (an answer file proves nothing: anyone with access could
/// write one); it disappears once its device deletes it after joining. `known` are already-parsed requests
/// by file id, `skip` request ids not to offer, `bad` files not to read again.
pub async fn scan<A: DriveApi>(
    api: &A,
    now: i64,
    known: &[Pending],
    skip: &HashSet<String>,
    bad: &mut HashSet<String>,
) -> Result<Vec<Pending>, String> {
    let reqs = api.list("t", REQ_TYPE).await.map_err(drive_message)?;
    let resps = api.list("t", RESP_TYPE).await.map_err(drive_message)?;
    for f in reqs.iter().chain(&resps) {
        if created(f).is_some_and(|c| now - c > TTL_MS + CLEANUP_SLACK_MS) {
            gone_ok(api.delete(&f.id).await)?;
        }
    }
    let mut candidates: Vec<(&FileMeta, &str, i64)> = reqs
        .iter()
        .filter(|f| is_type(f, REQ_TYPE) && !bad.contains(&f.id))
        .filter_map(|f| Some((f, prop(f, "r")?, created(f)?)))
        .filter(|(_, r, c)| {
            is_req_id(r) && now - c < TTL_MS && *c < now + FUTURE_SLACK_MS && !skip.contains(*r)
        })
        .collect();
    candidates.sort_by_key(|(_, _, c)| std::cmp::Reverse(*c));
    let mut out = Vec::new();
    for (f, r, c) in candidates {
        if out.len() >= MAX_SHOWN {
            break;
        }
        if let Some(p) = known.iter().find(|p| p.file_id == f.id) {
            out.push(p.clone());
            continue;
        }
        let bytes = match api.download(&f.id).await {
            Ok(b) => b,
            Err(DriveError::NotFound) => continue,
            Err(e) => return Err(drive_message(e)),
        };
        match Request::parse(&bytes, r) {
            // The listing's time decides expiry (the body's is informational).
            Ok(mut request) => {
                request.created_at = c;
                out.push(Pending {
                    file_id: f.id.clone(),
                    request,
                });
            }
            Err(_) => {
                bad.insert(f.id.clone());
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(kind: SecretKind, seed: u8) -> Secret {
        let s = Zeroizing::new([seed; 32]);
        Secret {
            kind,
            fingerprint: kind.keys(&s).fingerprint(),
            secret: s,
        }
    }

    fn request_of(j: &Joiner) -> Request {
        Request::parse(&j.request_body("MacBook-Pro", 1000), &j.req_hex()).unwrap()
    }

    #[test]
    fn approve_and_open_roundtrip() {
        for kind in [SecretKind::Code, SecretKind::Master] {
            let j = Joiner::new().unwrap();
            let req = request_of(&j);
            assert_eq!(req.label, "MacBook-Pro");
            assert_eq!(
                req.check_code(),
                j.check_code(),
                "both screens show the same code"
            );
            let s = secret(kind, 7);
            let body = req.seal(&s).unwrap();
            // Only public keys and ciphertext on Drive.
            assert!(!body.windows(32).any(|w| w == s.secret.as_slice()));
            assert!(!String::from_utf8_lossy(&body).contains(&B64.encode(*s.secret)));
            let got = j.open(&body).unwrap();
            assert_eq!(got.kind, kind);
            assert_eq!(*got.secret, *s.secret);
            assert_eq!(got.fingerprint, s.fingerprint);
        }
    }

    #[test]
    fn check_code_shape_and_binding() {
        let j = Joiner::new().unwrap();
        let c = j.check_code();
        assert_eq!(c.len(), 7);
        assert_eq!(&c[3..4], "-");
        assert!(c
            .bytes()
            .all(|b| b == b'-' || crypto::CROCKFORD.contains(&b)));
        // A swapped public key gives another code.
        let mut req = request_of(&j);
        req.pubkey[0] ^= 1;
        assert_ne!(req.check_code(), c);
        assert_ne!(Joiner::new().unwrap().check_code(), c);
    }

    #[test]
    fn tampered_or_foreign_answers_do_not_open() {
        let j = Joiner::new().unwrap();
        let req = request_of(&j);
        let body = req.seal(&secret(SecretKind::Code, 3)).unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        // Flipped ciphertext.
        let mut ct = B64.decode(v["ct"].as_str().unwrap()).unwrap();
        ct[0] ^= 1;
        let mut t = v.clone();
        t["ct"] = B64.encode(&ct).into();
        assert!(j.open(&serde_json::to_vec(&t).unwrap()).is_err());
        // Another sender key.
        let mut t = v.clone();
        t["pubkey"] = B64.encode([9u8; 32]).into();
        assert!(j.open(&serde_json::to_vec(&t).unwrap()).is_err());
        // An answer to another request (relabeled, or sealed for another device).
        let other = Joiner::new().unwrap();
        let mut t = v.clone();
        t["req_id"] = other.req_hex().into();
        assert!(j.open(&serde_json::to_vec(&t).unwrap()).is_err());
        assert!(other.open(&body).is_err());
        let for_other = request_of(&other)
            .seal(&secret(SecretKind::Code, 3))
            .unwrap();
        let mut t: serde_json::Value = serde_json::from_slice(&for_other).unwrap();
        t["req_id"] = j.req_hex().into();
        assert!(j.open(&serde_json::to_vec(&t).unwrap()).is_err());
        // A low-order public key is refused on both sides.
        let mut bad_req = req.clone();
        bad_req.pubkey = [0u8; 32];
        assert!(bad_req.seal(&secret(SecretKind::Code, 3)).is_err());
        v["pubkey"] = B64.encode([0u8; 32]).into();
        assert!(j.open(&serde_json::to_vec(&v).unwrap()).is_err());
        assert!(j.open(b"not json").is_err());
    }

    #[test]
    fn a_secret_that_does_not_match_its_fingerprint_is_refused() {
        let j = Joiner::new().unwrap();
        let mut s = secret(SecretKind::Code, 4);
        s.fingerprint = "0000-0000".into();
        let body = request_of(&j).seal(&s).unwrap();
        assert!(j.open(&body).is_err());
        // Same bits, other kind: another group, so refused as well.
        let mut s = secret(SecretKind::Code, 4);
        s.kind = SecretKind::Master;
        let body = request_of(&j).seal(&s).unwrap();
        assert!(j.open(&body).is_err());
    }

    #[test]
    fn malformed_requests_are_refused() {
        let j = Joiner::new().unwrap();
        let body = j.request_body("x", 1);
        assert!(Request::parse(&body, &Joiner::new().unwrap().req_hex()).is_err());
        assert!(Request::parse(b"{}", &j.req_hex()).is_err());
        let mut v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        v["pubkey"] = "AAAA".into();
        assert!(Request::parse(&serde_json::to_vec(&v).unwrap(), &j.req_hex()).is_err());
        assert!(Request::parse(&vec![b' '; MAX_FILE_BYTES + 1], &j.req_hex()).is_err());
    }

    #[test]
    fn labels_are_cleaned() {
        assert_eq!(sanitize_label("  Mac\u{202e}Book\n "), "MacBook");
        let long = "あ".repeat(40);
        assert_eq!(sanitize_label(&long).chars().count(), LABEL_MAX_CHARS + 1);
        assert!(!device_label().is_empty());
        assert!(device_label().chars().count() <= LABEL_MAX_CHARS + 1);
    }
}
