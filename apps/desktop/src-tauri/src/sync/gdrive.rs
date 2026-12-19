//! Google Drive transport (the app's private `appDataFolder`).
//!
//! Layout: one file per pushed batch, written only by its device:
//! `v1.<group_id>.<device_id>.<seq_start>-<seq_end>.bin`, with the same values
//! in `appProperties` (`v`, `g`, `d`, `s`, `e`, and `b=1` for a *base* file:
//! a device's first file, or the start of a compaction snapshot, i.e. no
//! earlier file of that device is needed). Content: one JSON envelope per
//! line, exactly what the relay carries (Google only sees ciphertext).
//!
//! Discovery: the Drive `changes` feed (`spaces=appDataFolder`) from a
//! persisted page token; a fresh start lists the group's files first. Polls
//! every 8 s, every 60 s after a while without news; local ops are pushed
//! right away (1 s debounce).
//!
//! Compaction: once a device has more than `compact_at` files since its last
//! base, it asks the engine for a snapshot of its state (`resync_requested`),
//! writes it as a new base file and deletes its older files. Readers skip
//! files that vanished; per-device sequence numbers dedupe the rest.
//!
//! Image blobs (image sync): `v1.<group_id>.blob.<blob_id>` with
//! `appProperties` `t=blob`, `g`, `d` (uploader) and `blob`. One file per
//! image, created only if no file of that name exists (same image on two
//! devices = one blob), downloaded on demand, deleted only by its uploader.
//! Batch readers ignore them (no `v`/`s`/`e`).
//!
//! Device linking (`pair.rs`): `v1.pair.req.<req_id>` / `v1.pair.resp.<req_id>`
//! with `t=pairreq` / `t=pairresp`. Batch readers ignore them; a change to
//! one wakes the pairing inbox (`pair_hint`).
//!
//! Wipe (`wipe`, "delete the sync data on Drive" in Settings): every file in
//! `appDataFolder` is this app's, so it lists the whole folder (no query) and
//! deletes everything, whatever the group or device.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::{sleep_until, Instant};
use zeroize::Zeroizing;

use super::http::{Http, Method, Request, Response};
use super::oauth::{self, Client, TokenError};
use super::transport::{Envelope, Incoming, Transport};

pub const NAME: &str = "gdrive";
pub const LOGIN_REQUIRED: &str = "ログインが必要です";
const API: &str = "https://www.googleapis.com/drive/v3";
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/files";
const DOWNLOADS_PER_RECV: usize = 16;
/// Larger bodies (image blobs) use a resumable upload: multipart is meant for small files.
const MULTIPART_MAX: usize = 4 * 1024 * 1024;
const ERR_BACKOFF_MAX: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub poll: Duration,
    pub idle_poll: Duration,
    /// Empty polls before switching to `idle_poll`.
    pub idle_after: u32,
    /// How long a file is held back while an earlier file of its device is missing.
    pub gap_wait: Duration,
    pub compact_at: usize,
    pub debounce: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(8),
            idle_poll: Duration::from_secs(60),
            idle_after: 8,
            gap_wait: Duration::from_secs(30),
            compact_at: 50,
            debounce: Duration::from_secs(1),
        }
    }
}

// ---------------------------------------------------------------- Drive API seam

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileMeta {
    pub id: String,
    pub name: String,
    pub props: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct Change {
    /// `None` when the file was removed / trashed.
    pub file: Option<FileMeta>,
}

#[derive(Debug, Default)]
pub struct ChangePage {
    pub changes: Vec<Change>,
    pub next_page_token: Option<String>,
    pub new_start_page_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveError {
    NotFound,
    /// Signed out or the grant was revoked.
    Auth,
    Other(String),
}

impl DriveError {
    fn message(self) -> String {
        match self {
            Self::NotFound => "Drive: ファイルが見つかりません".into(),
            Self::Auth => LOGIN_REQUIRED.into(),
            Self::Other(e) => e,
        }
    }
}

type DResult<T> = Result<T, DriveError>;

/// The handful of Drive v3 calls the transport needs (all in `appDataFolder`).
pub trait DriveApi: Send + 'static {
    fn start_page_token(&self) -> impl Future<Output = DResult<String>> + Send;
    fn changes(&self, page_token: &str) -> impl Future<Output = DResult<ChangePage>> + Send;
    /// Every (non-trashed) file whose appProperty `key` equals `value`.
    fn list(&self, key: &str, value: &str) -> impl Future<Output = DResult<Vec<FileMeta>>> + Send;
    /// Every file in `appDataFolder` (all of them are this app's: any group, any device).
    fn list_all(&self) -> impl Future<Output = DResult<Vec<FileMeta>>> + Send;
    fn download(&self, id: &str) -> impl Future<Output = DResult<Vec<u8>>> + Send;
    /// Returns the new file id.
    fn create(
        &self,
        name: &str,
        props: &[(&str, String)],
        body: Vec<u8>,
    ) -> impl Future<Output = DResult<String>> + Send;
    fn delete(&self, id: &str) -> impl Future<Output = DResult<()>> + Send;
}

// ---------------------------------------------------------------- tokens

pub type PersistToken = Box<dyn Fn(Option<&str>) + Send + Sync>;

/// Refresh token (from the keychain) and the short-lived access token (memory only).
pub struct DriveAuth {
    refresh: Mutex<Option<Zeroizing<String>>>,
    access: Mutex<Option<(Zeroizing<String>, Instant)>>,
    /// Called with a rotated refresh token, or `None` once it turned out to be invalid.
    persist: PersistToken,
}

impl DriveAuth {
    pub fn new(refresh: Option<String>, persist: PersistToken) -> Self {
        Self {
            refresh: Mutex::new(refresh.map(Zeroizing::new)),
            access: Mutex::new(None),
            persist,
        }
    }

    fn refresh_token(&self) -> Option<Zeroizing<String>> {
        crate::state::lock(&self.refresh).clone()
    }

    fn cached_access(&self) -> Option<Zeroizing<String>> {
        let a = crate::state::lock(&self.access);
        a.as_ref()
            .filter(|(_, exp)| *exp > Instant::now() + Duration::from_secs(60))
            .map(|(t, _)| t.clone())
    }

    fn drop_access(&self) {
        *crate::state::lock(&self.access) = None;
    }
}

// ---------------------------------------------------------------- real Drive

pub struct GoogleDrive<H: Http> {
    http: Arc<H>,
    client: Client,
    auth: Arc<DriveAuth>,
    backoff_base: Duration,
    max_attempts: u32,
}

/// Shares the HTTP client and the tokens (the transport and the pairing inbox).
impl<H: Http> Clone for GoogleDrive<H> {
    fn clone(&self) -> Self {
        Self {
            http: self.http.clone(),
            client: self.client,
            auth: self.auth.clone(),
            backoff_base: self.backoff_base,
            max_attempts: self.max_attempts,
        }
    }
}

#[derive(Deserialize)]
struct GErrorBody {
    error: GError,
}

#[derive(Deserialize)]
struct GError {
    #[serde(default)]
    message: String,
    #[serde(default)]
    errors: Vec<GErrorItem>,
}

#[derive(Deserialize)]
struct GErrorItem {
    #[serde(default)]
    reason: String,
}

fn google_error(r: &Response) -> (String, String) {
    match serde_json::from_slice::<GErrorBody>(&r.body) {
        Ok(b) => (
            b.error
                .errors
                .into_iter()
                .next()
                .map(|e| e.reason)
                .unwrap_or_default(),
            b.error.message,
        ),
        Err(_) => (String::new(), r.text().chars().take(200).collect()),
    }
}

fn retryable(r: &Response) -> bool {
    match r.status {
        429 | 500..=599 => true,
        403 => matches!(
            google_error(r).0.as_str(),
            "rateLimitExceeded" | "userRateLimitExceeded"
        ),
        _ => false,
    }
}

fn jitter(max: Duration) -> Duration {
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    let ms = max.as_millis().max(1) as u64;
    Duration::from_millis(u64::from(u32::from_le_bytes(b)) % ms)
}

#[derive(Deserialize)]
struct FileJson {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "appProperties")]
    app_properties: HashMap<String, String>,
    #[serde(default)]
    trashed: bool,
}

impl From<FileJson> for FileMeta {
    fn from(f: FileJson) -> Self {
        Self {
            id: f.id,
            name: f.name,
            props: f.app_properties,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileListJson {
    #[serde(default)]
    files: Vec<FileJson>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangeJson {
    #[serde(default)]
    removed: bool,
    file: Option<FileJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangeListJson {
    #[serde(default)]
    changes: Vec<ChangeJson>,
    next_page_token: Option<String>,
    new_start_page_token: Option<String>,
}

fn url_with(base: &str, query: &[(&str, &str)]) -> String {
    let mut u = url::Url::parse(base).expect("static Drive URL");
    u.query_pairs_mut().extend_pairs(query);
    u.into()
}

fn parse<T: for<'de> Deserialize<'de>>(r: &Response) -> DResult<T> {
    serde_json::from_slice(&r.body).map_err(|e| DriveError::Other(format!("Drive: {e}")))
}

impl<H: Http> GoogleDrive<H> {
    pub fn new(http: Arc<H>, client: Client, auth: Arc<DriveAuth>) -> Self {
        Self {
            http,
            client,
            auth,
            backoff_base: Duration::from_secs(1),
            max_attempts: 5,
        }
    }

    #[cfg(test)]
    fn with_backoff(mut self, base: Duration) -> Self {
        self.backoff_base = base;
        self
    }

    async fn access_token(&self) -> DResult<Zeroizing<String>> {
        if let Some(t) = self.auth.cached_access() {
            return Ok(t);
        }
        let refresh = self.auth.refresh_token().ok_or(DriveError::Auth)?;
        match oauth::refresh(&*self.http, self.client, &refresh).await {
            Ok(t) => {
                if let Some(r) = t.refresh_token.as_deref().filter(|r| *r != *refresh) {
                    *crate::state::lock(&self.auth.refresh) = Some(Zeroizing::new(r.to_string()));
                    (self.auth.persist)(Some(r));
                }
                let token = Zeroizing::new(t.access_token);
                let exp = Instant::now() + Duration::from_secs(t.expires_in.max(60));
                *crate::state::lock(&self.auth.access) = Some((token.clone(), exp));
                Ok(token)
            }
            Err(TokenError::Invalid) => {
                *crate::state::lock(&self.auth.refresh) = None;
                (self.auth.persist)(None);
                Err(DriveError::Auth)
            }
            Err(TokenError::Other(e)) => Err(DriveError::Other(e)),
        }
    }

    /// Authorized request: refreshes once on 401, retries 429 / 5xx / rate-limit
    /// 403 / network errors with exponential backoff and jitter.
    async fn call(&self, make: impl Fn() -> Request + Send + Sync) -> DResult<Response> {
        let mut refreshed = false;
        let mut attempt = 0u32;
        loop {
            let token = self.access_token().await?;
            let req = make().header("authorization", format!("Bearer {}", *token));
            drop(token);
            let last_error = match self.http.send(req).await {
                Ok(r) if r.ok() => return Ok(r),
                Ok(r) if r.status == 401 => {
                    self.auth.drop_access();
                    if refreshed {
                        return Err(DriveError::Auth);
                    }
                    refreshed = true;
                    continue;
                }
                Ok(r) if r.status == 404 => return Err(DriveError::NotFound),
                Ok(r) if retryable(&r) => format!("Drive: {} {}", r.status, google_error(&r).1),
                Ok(r) => {
                    let (reason, msg) = google_error(&r);
                    return Err(DriveError::Other(format!(
                        "Drive: {} {}",
                        r.status,
                        if msg.is_empty() { reason } else { msg }
                    )));
                }
                Err(e) => e,
            };
            attempt += 1;
            if attempt >= self.max_attempts {
                return Err(DriveError::Other(last_error));
            }
            let step = self.backoff_base * 2u32.pow(attempt - 1);
            tokio::time::sleep(step + jitter(step)).await;
        }
    }
}

#[derive(Deserialize)]
struct Created {
    id: String,
}

impl<H: Http> GoogleDrive<H> {
    /// Files in `appDataFolder` matching `q` (all of them for `None`), every page.
    async fn list_query(&self, q: Option<&str>) -> DResult<Vec<FileMeta>> {
        let mut out = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let mut query = vec![
                ("spaces", "appDataFolder"),
                ("pageSize", "1000"),
                ("fields", "nextPageToken,files(id,name,appProperties)"),
            ];
            if let Some(q) = q {
                query.push(("q", q));
            }
            if let Some(p) = &page {
                query.push(("pageToken", p));
            }
            let url = url_with(&format!("{API}/files"), &query);
            let r = self.call(|| Request::new(Method::Get, url.clone())).await?;
            let l: FileListJson = parse(&r)?;
            out.extend(l.files.into_iter().map(FileMeta::from));
            match l.next_page_token {
                Some(p) => page = Some(p),
                None => return Ok(out),
            }
        }
    }

    /// Resumable upload: start a session with the metadata, then PUT the body
    /// to the session URL Google returns (only ever on its upload endpoint).
    async fn create_resumable(&self, meta: Vec<u8>, body: Vec<u8>) -> DResult<String> {
        let url = url_with(UPLOAD, &[("uploadType", "resumable"), ("fields", "id")]);
        let len = body.len().to_string();
        let r = self
            .call(|| {
                Request::new(Method::Post, url.clone())
                    .header("x-upload-content-type", "application/octet-stream")
                    .header("x-upload-content-length", len.clone())
                    .body("application/json; charset=UTF-8", meta.clone())
            })
            .await?;
        let session = r
            .location
            .filter(|l| l.starts_with(&format!("{UPLOAD}?")))
            .ok_or_else(|| DriveError::Other("Drive: アップロードを開始できません".into()))?;
        let r = self
            .call(|| {
                Request::new(Method::Put, session.clone())
                    .body("application/octet-stream", body.clone())
            })
            .await?;
        Ok(parse::<Created>(&r)?.id)
    }
}

impl<H: Http> DriveApi for GoogleDrive<H> {
    async fn start_page_token(&self) -> DResult<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct T {
            start_page_token: String,
        }
        let url = format!("{API}/changes/startPageToken");
        let r = self.call(|| Request::new(Method::Get, url.clone())).await?;
        Ok(parse::<T>(&r)?.start_page_token)
    }

    async fn changes(&self, page_token: &str) -> DResult<ChangePage> {
        let url = url_with(
            &format!("{API}/changes"),
            &[
                ("pageToken", page_token),
                ("spaces", "appDataFolder"),
                ("pageSize", "1000"),
                (
                    "fields",
                    "nextPageToken,newStartPageToken,changes(removed,file(id,name,trashed,appProperties))",
                ),
            ],
        );
        let r = self.call(|| Request::new(Method::Get, url.clone())).await?;
        let c: ChangeListJson = parse(&r)?;
        Ok(ChangePage {
            changes: c
                .changes
                .into_iter()
                .map(|ch| Change {
                    file: ch
                        .file
                        .filter(|f| !ch.removed && !f.trashed)
                        .map(FileMeta::from),
                })
                .collect(),
            next_page_token: c.next_page_token,
            new_start_page_token: c.new_start_page_token,
        })
    }

    async fn list(&self, key: &str, value: &str) -> DResult<Vec<FileMeta>> {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('\'', "\\'");
        let q = format!(
            "appProperties has {{ key='{}' and value='{}' }} and trashed = false",
            esc(key),
            esc(value)
        );
        self.list_query(Some(&q)).await
    }

    async fn list_all(&self) -> DResult<Vec<FileMeta>> {
        self.list_query(None).await
    }

    async fn download(&self, id: &str) -> DResult<Vec<u8>> {
        let url = url_with(&format!("{API}/files/{id}"), &[("alt", "media")]);
        let r = self.call(|| Request::new(Method::Get, url.clone())).await?;
        Ok(r.body)
    }

    async fn create(&self, name: &str, props: &[(&str, String)], body: Vec<u8>) -> DResult<String> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Meta<'a> {
            name: &'a str,
            parents: [&'a str; 1],
            app_properties: HashMap<&'a str, &'a str>,
        }
        let meta = serde_json::to_vec(&Meta {
            name,
            parents: ["appDataFolder"],
            app_properties: props.iter().map(|(k, v)| (*k, v.as_str())).collect(),
        })
        .map_err(|e| DriveError::Other(e.to_string()))?;
        if body.len() > MULTIPART_MAX {
            return self.create_resumable(meta, body).await;
        }
        let mut rnd = [0u8; 12];
        getrandom::fill(&mut rnd).map_err(|e| DriveError::Other(e.to_string()))?;
        let boundary = format!("pastetense-{}", hex::encode(rnd));
        let mut multipart = Vec::with_capacity(body.len() + meta.len() + 256);
        multipart.extend_from_slice(
            format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n")
                .as_bytes(),
        );
        multipart.extend_from_slice(&meta);
        multipart.extend_from_slice(
            format!("\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n")
                .as_bytes(),
        );
        multipart.extend_from_slice(&body);
        multipart.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let url = url_with(UPLOAD, &[("uploadType", "multipart"), ("fields", "id")]);
        let ct = format!("multipart/related; boundary={boundary}");
        let r = self
            .call(|| Request::new(Method::Post, url.clone()).body(&ct, multipart.clone()))
            .await?;
        Ok(parse::<Created>(&r)?.id)
    }

    async fn delete(&self, id: &str) -> DResult<()> {
        let url = format!("{API}/files/{id}");
        self.call(|| Request::new(Method::Delete, url.clone()))
            .await
            .map(|_| ())
    }
}

// ---------------------------------------------------------------- wipe

/// Listing rounds of `wipe`: files another device creates meanwhile are caught
/// by the next round (bounded, in case a device keeps uploading).
const WIPE_ROUNDS: usize = 3;

/// Delete every file in the app's `appDataFolder`: every group, every device
/// (batches, bases, image blobs). Files already gone count as deleted by
/// someone else. Returns how many files this call deleted.
pub async fn wipe<A: DriveApi>(api: &A) -> Result<usize, String> {
    let mut deleted = 0;
    for _ in 0..WIPE_ROUNDS {
        let files = api.list_all().await.map_err(DriveError::message)?;
        if files.is_empty() {
            break;
        }
        for f in files {
            match api.delete(&f.id).await {
                Ok(()) => deleted += 1,
                Err(DriveError::NotFound) => {}
                Err(e) => return Err(e.message()),
            }
        }
    }
    Ok(deleted)
}

// ---------------------------------------------------------------- transport

/// One batch file as described by its appProperties.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Batch {
    id: String,
    group: String,
    device: String,
    start: u64,
    end: u64,
    base: bool,
}

impl Batch {
    fn from_meta(m: &FileMeta) -> Option<Self> {
        let p = &m.props;
        if p.get("v").map(String::as_str) != Some("1") {
            return None;
        }
        let start: u64 = p.get("s")?.parse().ok()?;
        let end: u64 = p.get("e")?.parse().ok()?;
        let device = p.get("d")?.clone();
        if start == 0 || end < start || !is_device_id(&device) {
            return None;
        }
        Some(Self {
            id: m.id.clone(),
            group: p.get("g")?.clone(),
            device,
            start,
            end,
            base: p.get("b").map(String::as_str) == Some("1"),
        })
    }
}

fn is_device_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn file_name(group: &str, device: &str, start: u64, end: u64) -> String {
    format!("v1.{group}.{device}.{start}-{end}.bin")
}

pub fn blob_name(group: &str, blob: &str) -> String {
    format!("v1.{group}.blob.{blob}")
}

fn is_blob(m: &FileMeta) -> bool {
    m.props.get("t").map(String::as_str) == Some("blob")
}

#[derive(Serialize, Deserialize, Default)]
struct Checkpoint {
    /// Drive changes page token; everything before it has been delivered.
    token: Option<String>,
}

/// Highest seq already applied for a device (the engine's dedupe cursor).
pub type Seen = Arc<dyn Fn(&str) -> u64 + Send + Sync>;

struct Held {
    batch: Batch,
    envelopes: Vec<Envelope>,
    since: Instant,
}

pub struct GDriveTransport<A: DriveApi> {
    api: A,
    group: String,
    device: String,
    seen: Seen,
    opts: Options,
    ckpt: Checkpoint,
    started: bool,
    /// This device's files in the current group, oldest first.
    own: Vec<Batch>,
    /// Files still to download, and the page token to commit once they are.
    queue: Vec<Batch>,
    queue_token: Option<String>,
    /// Files waiting for an earlier file of the same device.
    held: Vec<Held>,
    /// Compaction: snapshot ops `first..=last` queued by the engine.
    snapshot: Option<(u64, u64)>,
    compact_requested: bool,
    /// Own files ending below this seq are superseded by a snapshot.
    delete_below: u64,
    next_poll: Instant,
    empty_polls: u32,
    err_backoff: Duration,
    /// Woken when the changes feed shows a device-linking file.
    pair_hint: Option<Arc<tokio::sync::Notify>>,
}

impl<A: DriveApi> GDriveTransport<A> {
    pub fn new(
        api: A,
        group: &str,
        device: &str,
        seen: Seen,
        checkpoint: Option<String>,
        opts: Options,
    ) -> Self {
        Self {
            api,
            group: group.to_string(),
            device: device.to_string(),
            seen,
            opts,
            ckpt: checkpoint
                .and_then(|c| serde_json::from_str(&c).ok())
                .unwrap_or_default(),
            started: false,
            own: Vec::new(),
            queue: Vec::new(),
            queue_token: None,
            held: Vec::new(),
            snapshot: None,
            compact_requested: false,
            delete_below: 0,
            next_poll: Instant::now(),
            empty_polls: 0,
            err_backoff: opts.poll,
            pair_hint: None,
        }
    }

    /// Wake `hint` when a pairing request / answer shows up in the changes feed.
    pub fn with_pair_hint(mut self, hint: Arc<tokio::sync::Notify>) -> Self {
        self.pair_hint = Some(hint);
        self
    }

    fn sort(files: &mut [Batch]) {
        files.sort_by(|a, b| (&a.device, a.start).cmp(&(&b.device, b.start)));
    }

    /// First contact: own files (delete those of previous groups), and a full
    /// listing of the group when there is no page token yet.
    async fn init(&mut self) -> DResult<()> {
        let mine = self.api.list("d", &self.device).await?;
        let (mut own, other_groups): (Vec<Batch>, Vec<Batch>) = mine
            .iter()
            .filter_map(Batch::from_meta)
            .filter(|b| b.device == self.device)
            .partition(|b| b.group == self.group);
        // Blobs this device uploaded for a previous group.
        let old_blobs = mine.iter().filter(|m| {
            is_blob(m)
                && m.props.get("d") == Some(&self.device)
                && m.props.get("g") != Some(&self.group)
        });
        let old = other_groups
            .iter()
            .map(|b| b.id.as_str())
            .chain(old_blobs.map(|m| m.id.as_str()));
        for id in old {
            // Passphrase changed: the old group's files are dead weight.
            match self.api.delete(id).await {
                Ok(()) | Err(DriveError::NotFound) => {}
                Err(e) => return Err(e),
            }
        }
        own.sort_by_key(|b| b.start);
        let mut queue = Vec::new();
        let mut queue_token = None;
        if self.ckpt.token.is_none() {
            // Token first: nothing created during the listing is missed.
            queue_token = Some(self.api.start_page_token().await?);
            queue = self
                .api
                .list("g", &self.group)
                .await?
                .iter()
                .filter_map(Batch::from_meta)
                .filter(|b| b.group == self.group && b.device != self.device)
                .collect();
            Self::sort(&mut queue);
        }
        self.own = own;
        self.queue = queue;
        self.queue_token = queue_token;
        self.started = true;
        Ok(())
    }

    async fn poll_changes(&mut self) -> DResult<()> {
        let Some(mut token) = self.ckpt.token.clone() else {
            self.started = false;
            return Ok(());
        };
        let mut files = Vec::new();
        let new_token = loop {
            let page = self.api.changes(&token).await?;
            let pairing = page
                .changes
                .iter()
                .filter_map(|c| c.file.as_ref())
                .any(|f| {
                    matches!(
                        f.props.get("t").map(String::as_str),
                        Some(super::pair::REQ_TYPE | super::pair::RESP_TYPE)
                    )
                });
            if let (true, Some(hint)) = (pairing, &self.pair_hint) {
                hint.notify_one();
            }
            files.extend(
                page.changes
                    .iter()
                    .filter_map(|c| c.file.as_ref())
                    .filter_map(Batch::from_meta)
                    .filter(|b| b.group == self.group && b.device != self.device),
            );
            match (page.next_page_token, page.new_start_page_token) {
                (Some(next), _) => token = next,
                (None, Some(start)) => break start,
                (None, None) => break token,
            }
        };
        Self::sort(&mut files);
        files.dedup_by(|a, b| a.id == b.id);
        self.queue = files;
        self.queue_token = Some(new_token);
        Ok(())
    }

    /// Download up to `DOWNLOADS_PER_RECV` queued files and decide what to deliver.
    async fn download_some(&mut self) -> DResult<Vec<Envelope>> {
        let n = self.queue.len().min(DOWNLOADS_PER_RECV);
        let mut fetched = Vec::with_capacity(n);
        for b in &self.queue[..n] {
            let seen = (self.seen)(&b.device);
            if b.end <= seen {
                continue; // already have it (e.g. via the relay)
            }
            match self.api.download(&b.id).await {
                Ok(bytes) => fetched.push((b.clone(), parse_envelopes(&bytes, &b.device))),
                // Deleted by its device's compaction: superseded by a newer base file.
                Err(DriveError::NotFound) => {}
                Err(e) => return Err(e),
            }
        }
        // All awaits done: commit.
        self.queue.drain(..n);
        let now = Instant::now();
        self.held
            .extend(fetched.into_iter().map(|(batch, envelopes)| Held {
                batch,
                envelopes,
                since: now,
            }));
        self.held.sort_by(|a, b| {
            (&a.batch.device, a.batch.start).cmp(&(&b.batch.device, b.batch.start))
        });
        let mut out = Vec::new();
        let mut ends: HashMap<String, u64> = HashMap::new();
        let gap_wait = self.opts.gap_wait;
        let seen = self.seen.clone();
        self.held.retain_mut(|h| {
            let end = ends
                .entry(h.batch.device.clone())
                .or_insert_with(|| seen(&h.batch.device));
            if h.batch.end <= *end {
                return false;
            }
            let in_order = h.batch.start <= *end + 1;
            if in_order || h.batch.base || now.duration_since(h.since) >= gap_wait {
                *end = h.batch.end;
                out.append(&mut h.envelopes);
                false
            } else {
                true
            }
        });
        Ok(out)
    }

    async fn step(&mut self) -> DResult<Incoming> {
        if !self.started {
            self.init().await?;
        } else if self.queue.is_empty() {
            self.poll_changes().await?;
        }
        let envelopes = self.download_some().await?;
        let done = self.queue.is_empty();
        if done {
            if let Some(t) = self.queue_token.take() {
                self.ckpt.token = Some(t);
            }
            if envelopes.is_empty() {
                self.empty_polls = self.empty_polls.saturating_add(1);
            } else {
                self.empty_polls = 0;
            }
            let wait = if !self.held.is_empty() {
                self.opts.poll.min(self.opts.gap_wait)
            } else if self.empty_polls >= self.opts.idle_after {
                self.opts.idle_poll
            } else {
                self.opts.poll
            };
            self.next_poll = Instant::now() + wait;
        }
        Ok(Incoming {
            envelopes,
            checkpoint: serde_json::to_string(&self.ckpt).ok(),
            resync_requested: std::mem::take(&mut self.compact_requested),
            connected: true,
            synced: done,
        })
    }

    /// Files of blob `id` in this group.
    async fn blob_files(&mut self, id: &str) -> DResult<Vec<FileMeta>> {
        Ok(self
            .api
            .list("blob", id)
            .await?
            .into_iter()
            .filter(|m| is_blob(m) && m.props.get("g") == Some(&self.group))
            .collect())
    }

    fn files_since_base(&self) -> usize {
        let from = self.own.iter().rposition(|b| b.base).unwrap_or(0);
        self.own.len() - from
    }

    /// Delete own files superseded by a pushed snapshot. Failures are retried after the next push.
    async fn delete_superseded(&mut self) {
        while let Some(pos) = self.own.iter().position(|b| b.end < self.delete_below) {
            match self.api.delete(&self.own[pos].id).await {
                Ok(()) | Err(DriveError::NotFound) => {
                    self.own.remove(pos);
                }
                Err(_) => return,
            }
        }
    }
}

fn parse_envelopes(bytes: &[u8], device: &str) -> Vec<Envelope> {
    bytes
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
        .filter_map(|l| serde_json::from_slice::<Envelope>(l).ok())
        .filter(|e| e.d == device)
        .collect()
}

impl<A: DriveApi> Transport for GDriveTransport<A> {
    fn name(&self) -> &'static str {
        NAME
    }

    fn push_debounce(&self) -> Duration {
        self.opts.debounce
    }

    fn snapshot_queued(&mut self, range: Option<(u64, u64)>) {
        self.snapshot = range;
    }

    async fn push(&mut self, envelopes: Vec<Envelope>) -> Result<(), String> {
        let (Some(first), Some(last)) = (envelopes.first(), envelopes.last()) else {
            return Ok(());
        };
        let (start, end) = (first.s, last.s);
        if !self.started {
            self.init().await.map_err(DriveError::message)?;
        }
        let base = self.own.is_empty()
            || self
                .snapshot
                .is_some_and(|(first, _)| (start..=end).contains(&first));
        let mut body = Vec::new();
        for env in &envelopes {
            serde_json::to_writer(&mut body, env).map_err(|e| e.to_string())?;
            body.push(b'\n');
        }
        let mut props = vec![
            ("v", "1".to_string()),
            ("g", self.group.clone()),
            ("d", self.device.clone()),
            ("s", start.to_string()),
            ("e", end.to_string()),
        ];
        if base {
            props.push(("b", "1".into()));
        }
        let name = file_name(&self.group, &self.device, start, end);
        let id = self
            .api
            .create(&name, &props, body)
            .await
            .map_err(DriveError::message)?;
        self.own.push(Batch {
            id,
            group: self.group.clone(),
            device: self.device.clone(),
            start,
            end,
            base,
        });
        if let Some((first, last)) = self.snapshot {
            if end >= last {
                self.snapshot = None;
                self.delete_below = self.delete_below.max(first);
            }
        } else if self.files_since_base() > self.opts.compact_at {
            // Ask the engine for a snapshot (delivered with the next `recv`).
            self.compact_requested = true;
            self.next_poll = Instant::now();
        }
        self.delete_superseded().await;
        // Activity: keep polling at the fast rate for a while.
        self.empty_polls = 0;
        self.next_poll = self.next_poll.min(Instant::now() + self.opts.poll);
        Ok(())
    }

    fn blobs(&self) -> bool {
        true
    }

    async fn put_blob(&mut self, id: &str, sealed: Vec<u8>) -> Result<bool, String> {
        if !self
            .blob_files(id)
            .await
            .map_err(DriveError::message)?
            .is_empty()
        {
            return Ok(false);
        }
        let props = [
            ("t", "blob".to_string()),
            ("g", self.group.clone()),
            ("d", self.device.clone()),
            ("blob", id.to_string()),
        ];
        self.api
            .create(&blob_name(&self.group, id), &props, sealed)
            .await
            .map_err(DriveError::message)?;
        Ok(true)
    }

    async fn get_blob(&mut self, id: &str) -> Result<Option<Vec<u8>>, String> {
        for f in self.blob_files(id).await.map_err(DriveError::message)? {
            match self.api.download(&f.id).await {
                Ok(bytes) => return Ok(Some(bytes)),
                Err(DriveError::NotFound) => {}
                Err(e) => return Err(e.message()),
            }
        }
        Ok(None)
    }

    async fn delete_blob(&mut self, id: &str) -> Result<(), String> {
        let files = self.blob_files(id).await.map_err(DriveError::message)?;
        for f in files
            .iter()
            .filter(|f| f.props.get("d") == Some(&self.device))
        {
            match self.api.delete(&f.id).await {
                Ok(()) | Err(DriveError::NotFound) => {}
                Err(e) => return Err(e.message()),
            }
        }
        Ok(())
    }

    async fn recv(&mut self) -> Result<Incoming, String> {
        if self.queue.is_empty() && !self.compact_requested {
            sleep_until(self.next_poll).await;
        }
        match self.step().await {
            Ok(inc) => {
                self.err_backoff = self.opts.poll;
                Ok(inc)
            }
            Err(e) => {
                self.next_poll = Instant::now() + self.err_backoff;
                self.err_backoff = (self.err_backoff * 2).min(ERR_BACKOFF_MAX);
                Err(e.message())
            }
        }
    }
}

// ---------------------------------------------------------------- in-memory fake

#[cfg(test)]
pub mod fake {
    use std::collections::BTreeMap;

    use super::*;

    #[derive(Default)]
    struct State {
        files: BTreeMap<String, (FileMeta, Vec<u8>)>,
        /// Change log: file id per change (Drive reports the file's current state).
        log: Vec<String>,
        next_id: u64,
        /// Files removed right before their first download (race with compaction).
        vanish_on_download: Vec<String>,
    }

    /// Files + changes feed + page tokens, shared by every "device" in a test.
    #[derive(Clone, Default)]
    pub struct FakeDrive(Arc<Mutex<State>>);

    impl FakeDrive {
        fn st(&self) -> std::sync::MutexGuard<'_, State> {
            crate::state::lock(&self.0)
        }

        pub fn files(&self) -> Vec<(FileMeta, Vec<u8>)> {
            self.st().files.values().cloned().collect()
        }

        pub fn remove(&self, id: &str) {
            let mut st = self.st();
            st.files.remove(id);
            st.log.push(id.to_string());
        }

        pub fn vanish_on_download(&self, id: &str) {
            self.st().vanish_on_download.push(id.to_string());
        }

        /// Flips one byte of a file's body (a corrupted or tampered upload).
        pub fn tamper(&self, id: &str) {
            if let Some((_, body)) = self.st().files.get_mut(id) {
                if let Some(b) = body.last_mut() {
                    *b ^= 0x40;
                }
            }
        }
    }

    impl DriveApi for FakeDrive {
        async fn start_page_token(&self) -> DResult<String> {
            Ok((self.st().log.len() + 1).to_string())
        }

        async fn changes(&self, page_token: &str) -> DResult<ChangePage> {
            const PAGE: usize = 3;
            let st = self.st();
            let from: usize = page_token
                .parse::<usize>()
                .map_err(|_| DriveError::Other("bad token".into()))?
                .saturating_sub(1);
            let to = st.log.len().min(from + PAGE);
            let changes = st.log[from.min(to)..to]
                .iter()
                .map(|id| Change {
                    file: st.files.get(id).map(|(m, _)| m.clone()),
                })
                .collect();
            let more = to < st.log.len();
            Ok(ChangePage {
                changes,
                next_page_token: more.then(|| (to + 1).to_string()),
                new_start_page_token: (!more).then(|| (st.log.len() + 1).to_string()),
            })
        }

        async fn list(&self, key: &str, value: &str) -> DResult<Vec<FileMeta>> {
            Ok(self
                .st()
                .files
                .values()
                .filter(|(m, _)| m.props.get(key).map(String::as_str) == Some(value))
                .map(|(m, _)| m.clone())
                .collect())
        }

        async fn list_all(&self) -> DResult<Vec<FileMeta>> {
            Ok(self.st().files.values().map(|(m, _)| m.clone()).collect())
        }

        async fn download(&self, id: &str) -> DResult<Vec<u8>> {
            let mut st = self.st();
            if let Some(pos) = st.vanish_on_download.iter().position(|v| v == id) {
                st.vanish_on_download.remove(pos);
                st.files.remove(id);
                st.log.push(id.to_string());
            }
            st.files
                .get(id)
                .map(|(_, b)| b.clone())
                .ok_or(DriveError::NotFound)
        }

        async fn create(
            &self,
            name: &str,
            props: &[(&str, String)],
            body: Vec<u8>,
        ) -> DResult<String> {
            let mut st = self.st();
            st.next_id += 1;
            let id = format!("f{:04}", st.next_id);
            let meta = FileMeta {
                id: id.clone(),
                name: name.to_string(),
                props: props
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.clone()))
                    .collect(),
            };
            st.files.insert(id.clone(), (meta, body));
            st.log.push(id.clone());
            Ok(id)
        }

        async fn delete(&self, id: &str) -> DResult<()> {
            let mut st = self.st();
            if st.files.remove(id).is_none() {
                return Err(DriveError::NotFound);
            }
            st.log.push(id.to_string());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::fake::FakeDrive;
    use super::*;

    fn env(d: &str, s: u64) -> Envelope {
        Envelope {
            d: d.into(),
            s,
            c: format!("c{s}"),
        }
    }

    fn opts() -> Options {
        Options {
            poll: Duration::from_millis(1),
            idle_poll: Duration::from_millis(1),
            idle_after: 1,
            gap_wait: Duration::from_secs(3600),
            compact_at: 3,
            debounce: Duration::ZERO,
        }
    }

    /// A transport whose engine-side "seen" cursor is a shared map.
    fn transport(
        drive: &FakeDrive,
        device: &str,
    ) -> (GDriveTransport<FakeDrive>, Arc<Mutex<HashMap<String, u64>>>) {
        let seen: Arc<Mutex<HashMap<String, u64>>> = Arc::default();
        let s = seen.clone();
        let t = GDriveTransport::new(
            drive.clone(),
            "group1",
            device,
            Arc::new(move |d: &str| crate::state::lock(&s).get(d).copied().unwrap_or(0)),
            None,
            opts(),
        );
        (t, seen)
    }

    /// Drain everything currently available, applying it to `seen` like the engine.
    fn pull(t: &mut GDriveTransport<FakeDrive>, seen: &Mutex<HashMap<String, u64>>) -> Vec<u64> {
        tauri::async_runtime::block_on(async {
            let mut got = Vec::new();
            loop {
                let inc = t.recv().await.unwrap();
                for e in &inc.envelopes {
                    let mut s = crate::state::lock(seen);
                    let cur = s.entry(e.d.clone()).or_default();
                    if e.s > *cur {
                        *cur = e.s;
                        got.push(e.s);
                    }
                }
                if inc.synced {
                    return got;
                }
            }
        })
    }

    fn push(t: &mut GDriveTransport<FakeDrive>, from: u64, to: u64) {
        let envs = (from..=to).map(|s| env(&t.device.clone(), s)).collect();
        tauri::async_runtime::block_on(t.push(envs)).unwrap();
    }

    #[test]
    fn writes_named_files_and_reads_others_in_order() {
        let drive = FakeDrive::default();
        let (mut a, _) = transport(&drive, "aaaa");
        let (mut b, b_seen) = transport(&drive, "bbbb");
        push(&mut a, 1, 2);
        push(&mut a, 3, 3);
        let files = drive.files();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].0.name, "v1.group1.aaaa.1-2.bin");
        assert_eq!(files[0].0.props["b"], "1", "first file is a base");
        assert!(!files[1].0.props.contains_key("b"));

        assert_eq!(pull(&mut b, &b_seen), [1, 2, 3]);
        push(&mut a, 4, 5);
        assert_eq!(pull(&mut b, &b_seen), [4, 5]);
        assert_eq!(pull(&mut b, &b_seen), Vec::<u64>::new());
        // Own files are never read back.
        let (mut a2, a_seen) = transport(&drive, "aaaa");
        assert!(pull(&mut a2, &a_seen).is_empty());
    }

    #[test]
    fn deleted_files_are_skipped() {
        let drive = FakeDrive::default();
        let (mut a, _) = transport(&drive, "aaaa");
        push(&mut a, 1, 1);
        push(&mut a, 2, 2);
        push(&mut a, 3, 3);
        let ids: Vec<String> = drive.files().into_iter().map(|(m, _)| m.id).collect();
        // One file disappears between listing and download, one before listing.
        drive.vanish_on_download(&ids[1]);
        let (mut b, b_seen) = transport(&drive, "bbbb");
        let mut b_opts = opts();
        b_opts.gap_wait = Duration::ZERO;
        b.opts = b_opts;
        assert_eq!(pull(&mut b, &b_seen), [1, 3]);
    }

    #[test]
    fn gap_holds_back_until_the_missing_file_arrives() {
        let drive = FakeDrive::default();
        let (mut a, _) = transport(&drive, "aaaa");
        push(&mut a, 1, 1);
        let (mut b, b_seen) = transport(&drive, "bbbb");
        assert_eq!(pull(&mut b, &b_seen), [1]);
        // Seq 2 file shows up late (eventual consistency), 3 first.
        push(&mut a, 2, 2);
        let late = drive
            .files()
            .into_iter()
            .find(|(m, _)| m.props["s"] == "2")
            .unwrap();
        drive.remove(&late.0.id);
        push(&mut a, 3, 3);
        assert!(pull(&mut b, &b_seen).is_empty(), "3 is held back");
        let props: Vec<(&str, String)> = late
            .0
            .props
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect();
        tauri::async_runtime::block_on(drive.create(&late.0.name, &props, late.1.clone())).unwrap();
        assert_eq!(pull(&mut b, &b_seen), [2, 3]);
    }

    #[test]
    fn compaction_requests_snapshot_and_deletes_older_files() {
        let drive = FakeDrive::default();
        let (mut a, _) = transport(&drive, "aaaa");
        for s in 1..=4 {
            push(&mut a, s, s);
        }
        assert!(a.compact_requested, "4 files since base > compact_at 3");
        let inc = tauri::async_runtime::block_on(a.recv()).unwrap();
        assert!(inc.resync_requested);
        // Engine queues snapshot seqs 5..=6; they go out in two pushes.
        a.snapshot_queued(Some((5, 6)));
        push(&mut a, 5, 5);
        assert_eq!(
            drive.files().len(),
            5,
            "nothing deleted before the snapshot is complete"
        );
        push(&mut a, 6, 6);
        let left: Vec<String> = drive.files().into_iter().map(|(m, _)| m.name).collect();
        assert_eq!(left, ["v1.group1.aaaa.5-5.bin", "v1.group1.aaaa.6-6.bin"]);
        assert_eq!(drive.files()[0].0.props["b"], "1");

        // Late joiner: base file → no gap wait despite seq starting at 5.
        let (mut c, c_seen) = transport(&drive, "cccc");
        assert_eq!(pull(&mut c, &c_seen), [5, 6]);
    }

    #[test]
    fn group_switch_deletes_own_old_files() {
        let drive = FakeDrive::default();
        let (mut a, _) = transport(&drive, "aaaa");
        push(&mut a, 1, 1);
        let seen: Seen = Arc::new(|_: &str| 0);
        let mut a2 = GDriveTransport::new(drive.clone(), "group2", "aaaa", seen, None, opts());
        tauri::async_runtime::block_on(a2.recv()).unwrap();
        assert!(drive.files().is_empty());
    }

    // ------------------------------------------------------------ HTTP layer

    struct Scripted {
        replies: Mutex<VecDeque<(u16, &'static str)>>,
        log: Mutex<Vec<(String, Option<String>)>>,
        refreshes: AtomicUsize,
    }

    impl Scripted {
        fn new(replies: &[(u16, &'static str)]) -> Arc<Self> {
            Arc::new(Self {
                replies: Mutex::new(replies.iter().copied().collect()),
                log: Mutex::default(),
                refreshes: AtomicUsize::new(0),
            })
        }
    }

    impl Http for Scripted {
        async fn send(&self, req: Request) -> Result<Response, String> {
            let auth = req
                .headers
                .iter()
                .find(|(k, _)| *k == "authorization")
                .map(|(_, v)| v.clone());
            crate::state::lock(&self.log).push((req.url.clone(), auth));
            if req.url == oauth::TOKEN_URL {
                let n = self.refreshes.fetch_add(1, Ordering::SeqCst) + 1;
                let body = String::from_utf8(req.body).unwrap();
                assert!(body.contains("grant_type=refresh_token"), "{body}");
                return Ok(Response {
                    status: 200,
                    body: format!(r#"{{"access_token":"at{n}","expires_in":3599}}"#).into_bytes(),
                    location: None,
                });
            }
            let (status, body) = crate::state::lock(&self.replies)
                .pop_front()
                .expect("unexpected request");
            // "SESSION": a resumable upload session (Location header, empty body).
            let session = body == "SESSION";
            Ok(Response {
                status,
                body: if session {
                    Vec::new()
                } else {
                    body.as_bytes().to_vec()
                },
                location: session.then(|| format!("{UPLOAD}?uploadType=resumable&upload_id=s1")),
            })
        }
    }

    const CLIENT: Client = Client {
        id: "cid",
        secret: "s",
    };

    fn google(
        http: &Arc<Scripted>,
        persisted: Arc<Mutex<Vec<Option<String>>>>,
    ) -> GoogleDrive<Scripted> {
        let auth = Arc::new(DriveAuth::new(
            Some("rt".into()),
            Box::new(move |t| crate::state::lock(&persisted).push(t.map(str::to_string))),
        ));
        GoogleDrive::new(http.clone(), CLIENT, auth).with_backoff(Duration::from_millis(1))
    }

    #[test]
    fn refreshes_access_token_on_401() {
        let http = Scripted::new(&[
            (200, r#"{"startPageToken":"7"}"#),
            (
                401,
                r#"{"error":{"code":401,"message":"Invalid Credentials"}}"#,
            ),
            (200, r#"{"startPageToken":"8"}"#),
        ]);
        let g = google(&http, Arc::default());
        tauri::async_runtime::block_on(async {
            assert_eq!(g.start_page_token().await.unwrap(), "7");
            assert_eq!(g.start_page_token().await.unwrap(), "8");
        });
        let log = crate::state::lock(&http.log).clone();
        let auths: Vec<_> = log.iter().filter_map(|(_, a)| a.clone()).collect();
        assert_eq!(auths, ["Bearer at1", "Bearer at1", "Bearer at2"]);
        assert_eq!(http.refreshes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn backs_off_on_rate_limits_and_server_errors() {
        let http = Scripted::new(&[
            (429, "{}"),
            (
                403,
                r#"{"error":{"code":403,"message":"slow down","errors":[{"reason":"userRateLimitExceeded"}]}}"#,
            ),
            (503, "unavailable"),
            (200, r#"{"startPageToken":"1"}"#),
            // Non-retryable 403 surfaces at once.
            (
                403,
                r#"{"error":{"code":403,"message":"Drive API is disabled","errors":[{"reason":"accessNotConfigured"}]}}"#,
            ),
            (404, "{}"),
        ]);
        let g = google(&http, Arc::default());
        tauri::async_runtime::block_on(async {
            assert_eq!(g.start_page_token().await.unwrap(), "1");
            let e = g.start_page_token().await.unwrap_err();
            assert!(
                matches!(&e, DriveError::Other(m) if m.contains("disabled")),
                "{e:?}"
            );
            assert_eq!(g.download("x").await.unwrap_err(), DriveError::NotFound);
        });
        assert_eq!(http.refreshes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn gives_up_after_max_attempts() {
        let http = Scripted::new(&[(500, ""); 5]);
        let g = google(&http, Arc::default());
        let e = tauri::async_runtime::block_on(g.start_page_token()).unwrap_err();
        assert!(matches!(e, DriveError::Other(m) if m.contains("500")));
    }

    #[test]
    fn invalid_refresh_token_signs_out() {
        struct Revoked;
        impl Http for Revoked {
            async fn send(&self, _req: Request) -> Result<Response, String> {
                Ok(Response {
                    status: 400,
                    body: br#"{"error":"invalid_grant"}"#.to_vec(),
                    location: None,
                })
            }
        }
        let persisted: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let p = persisted.clone();
        let auth = Arc::new(DriveAuth::new(
            Some("rt".into()),
            Box::new(move |t| crate::state::lock(&p).push(t.map(str::to_string))),
        ));
        let g = GoogleDrive::new(Arc::new(Revoked), CLIENT, auth.clone());
        let e = tauri::async_runtime::block_on(g.start_page_token()).unwrap_err();
        assert_eq!(e, DriveError::Auth);
        assert_eq!(e.message(), LOGIN_REQUIRED);
        assert!(auth.refresh_token().is_none());
        assert_eq!(*crate::state::lock(&persisted), [None]);
    }

    #[test]
    fn wipe_lists_every_page_and_deletes_everything() {
        let http = Scripted::new(&[
            // Round 1: two pages of the whole appDataFolder (no query filter).
            (
                200,
                r#"{"nextPageToken":"p2","files":[{"id":"a","name":"v1.g1.d1.1-1.bin"},{"id":"b","name":"v1.g2.blob.x","appProperties":{"t":"blob"}}]}"#,
            ),
            (200, r#"{"files":[{"id":"c","name":"stray"}]}"#),
            (204, ""),
            // Rate limited once: retried with backoff.
            (429, "{}"),
            (204, ""),
            // Already gone (deleted by its device meanwhile): fine, not counted.
            (404, "{}"),
            // Round 2: a file created during round 1.
            (200, r#"{"files":[{"id":"d","name":"v1.g1.d2.5-5.bin"}]}"#),
            (204, ""),
            // Round 3: empty.
            (200, r#"{"files":[]}"#),
        ]);
        let g = google(&http, Arc::default());
        let n = tauri::async_runtime::block_on(wipe(&g)).unwrap();
        assert_eq!(n, 3);
        let log = crate::state::lock(&http.log).clone();
        let lists: Vec<_> = log.iter().filter(|(u, _)| u.contains("/files?")).collect();
        assert_eq!(lists.len(), 4);
        for (u, _) in &lists {
            assert!(
                u.contains("spaces=appDataFolder") && !u.contains("q="),
                "{u}"
            );
        }
        assert!(lists[1].0.contains("pageToken=p2"));
        let deletes: Vec<_> = log
            .iter()
            .filter(|(u, _)| u.starts_with(&format!("{API}/files/")))
            .map(|(u, _)| u.rsplit('/').next().unwrap().to_string())
            .collect();
        assert_eq!(deletes, ["a", "b", "b", "c", "d"]);
        assert!(crate::state::lock(&http.replies).is_empty());
    }

    #[test]
    fn multipart_upload_and_change_parsing() {
        let http = Scripted::new(&[
            (200, r#"{"id":"new1"}"#),
            (
                200,
                r#"{"newStartPageToken":"9","changes":[
                    {"removed":true,"fileId":"x"},
                    {"removed":false,"file":{"id":"t","name":"n","trashed":true,"appProperties":{"v":"1"}}},
                    {"removed":false,"file":{"id":"ok","name":"n","appProperties":{"v":"1","g":"g"}}}]}"#,
            ),
        ]);
        let g = google(&http, Arc::default());
        tauri::async_runtime::block_on(async {
            let id = g
                .create(
                    "v1.g.d.1-2.bin",
                    &[("g", "g".into())],
                    b"{\"d\":1}\n".to_vec(),
                )
                .await
                .unwrap();
            assert_eq!(id, "new1");
            let page = g.changes("8").await.unwrap();
            let files: Vec<_> = page
                .changes
                .iter()
                .map(|c| c.file.as_ref().map(|f| f.id.as_str()))
                .collect();
            assert_eq!(files, [None, None, Some("ok")]);
            assert_eq!(page.new_start_page_token.as_deref(), Some("9"));
        });
        let log = crate::state::lock(&http.log).clone();
        assert!(log[1].0.starts_with(UPLOAD) && log[1].0.contains("uploadType=multipart"));
        assert!(log[2].0.contains("spaces=appDataFolder") && log[2].0.contains("pageToken=8"));
    }

    #[test]
    fn large_bodies_use_a_resumable_upload() {
        let http = Scripted::new(&[(200, "SESSION"), (200, r#"{"id":"big1"}"#)]);
        let g = google(&http, Arc::default());
        let id = tauri::async_runtime::block_on(g.create(
            "v1.g.blob.b",
            &[("t", "blob".into())],
            vec![7u8; MULTIPART_MAX + 1],
        ))
        .unwrap();
        assert_eq!(id, "big1");
        let log = crate::state::lock(&http.log).clone();
        assert!(log[1].0.contains("uploadType=resumable"), "{log:?}");
        assert_eq!(
            log[2].0,
            format!("{UPLOAD}?uploadType=resumable&upload_id=s1")
        );

        // A session URL anywhere else is refused.
        let http = Scripted::new(&[(200, "{}")]);
        let g = google(&http, Arc::default());
        let e = tauri::async_runtime::block_on(g.create("n", &[], vec![0u8; MULTIPART_MAX + 1]))
            .unwrap_err();
        assert!(matches!(e, DriveError::Other(_)), "{e:?}");
    }

    #[test]
    fn blobs_are_created_once_and_found_by_id() {
        let drive = FakeDrive::default();
        let (mut a, _) = transport(&drive, "aaaa");
        let (mut b, _) = transport(&drive, "bbbb");
        tauri::async_runtime::block_on(async {
            assert!(a.put_blob("b1", b"sealed".to_vec()).await.unwrap());
            // Same image on another device: already there, not owned.
            assert!(!b.put_blob("b1", b"other".to_vec()).await.unwrap());
            assert_eq!(
                b.get_blob("b1").await.unwrap().as_deref(),
                Some(&b"sealed"[..])
            );
            assert_eq!(b.get_blob("nope").await.unwrap(), None);
            // Only the uploader deletes it.
            b.delete_blob("b1").await.unwrap();
            assert!(a.get_blob("b1").await.unwrap().is_some());
            a.delete_blob("b1").await.unwrap();
            assert_eq!(b.get_blob("b1").await.unwrap(), None);
        });
        // Batch readers skip blob files.
        tauri::async_runtime::block_on(a.put_blob("b2", b"x".to_vec())).unwrap();
        let files = drive.files();
        assert_eq!(files[0].0.name, "v1.group1.blob.b2");
        assert!(Batch::from_meta(&files[0].0).is_none());
        let (mut c, c_seen) = transport(&drive, "cccc");
        assert!(pull(&mut c, &c_seen).is_empty());
        // A passphrase change removes the uploader's old blobs too.
        let seen: Seen = Arc::new(|_: &str| 0);
        let mut a2 = GDriveTransport::new(drive.clone(), "group2", "aaaa", seen, None, opts());
        tauri::async_runtime::block_on(a2.recv()).unwrap();
        assert!(drive.files().is_empty());
    }
}
