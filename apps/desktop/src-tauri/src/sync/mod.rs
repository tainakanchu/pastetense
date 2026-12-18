//! Cross-device sync (experimental).
//!
//! Local changes become ops (`op.rs`) stored in an outbox (`store.rs`), are
//! sealed end-to-end (`crypto.rs`) and handed to one or two transports:
//! Google Drive's app-private folder (`gdrive.rs`, the default) and the
//! optional relay for instant sync (`relay.rs`). Incoming ops are merged
//! deterministically and applied to the history table only (never to the
//! clipboard).

pub mod crypto;
pub mod gdrive;
pub mod http;
pub mod oauth;
pub mod op;
pub mod relay;
pub mod store;
pub mod transport;

use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tauri::async_runtime::JoinHandle;
use tokio::sync::watch;
use zeroize::Zeroizing;

use crate::db;
use crate::images::{self, ImageStore};
use crate::state::lock;
use crypto::keystore::{self, SecretStore};
use crypto::Keys;
use gdrive::{DriveApi, DriveAuth, GDriveTransport, GoogleDrive};
use relay::RelayTransport;
use tokio::sync::oneshot;
use transport::{Incoming, Transport};

pub type Db = Arc<Mutex<Connection>>;
pub type OnChange = Arc<dyn Fn() + Send + Sync>;

/// Approximate op JSON per push (sealed + base64 stays well under 1 MiB).
const PUSH_BATCH_BYTES: usize = 512 * 1024;
/// Image blobs moved per loop turn (each up to `store::SYNC_MAX_IMAGE_BYTES`).
const BLOBS_PER_TURN: usize = 4;

/// Keychain account of the Google refresh token.
const DRIVE_ACCOUNT: &str = "google-drive-refresh-token";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncMode {
    #[default]
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "gdrive")]
    Gdrive,
    #[serde(rename = "relay")]
    Relay,
    #[serde(rename = "gdrive+relay")]
    GdriveRelay,
}

impl SyncMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Gdrive => "gdrive",
            Self::Relay => "relay",
            Self::GdriveRelay => "gdrive+relay",
        }
    }

    /// Also migrates the removed shared-folder modes: `folder` → off (that
    /// setup needs a Google sign-in first), `both` → Drive + relay.
    pub fn parse(s: &str) -> Self {
        match s {
            "gdrive" => Self::Gdrive,
            "relay" => Self::Relay,
            "gdrive+relay" | "both" => Self::GdriveRelay,
            _ => Self::Off,
        }
    }

    fn gdrive(self) -> bool {
        matches!(self, Self::Gdrive | Self::GdriveRelay)
    }

    fn relay(self) -> bool {
        matches!(self, Self::Relay | Self::GdriveRelay)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncConfig {
    pub mode: SyncMode,
    pub relay_url: String,
    /// Image sync (opt-in). Only takes effect with Drive in the mode.
    pub images: bool,
}

impl SyncConfig {
    pub fn from_settings(s: &db::Settings) -> Self {
        Self {
            mode: s.sync_mode,
            relay_url: s.sync_relay_url.clone(),
            images: s.sync_images,
        }
    }

    /// Image ops and blobs only when Drive carries the blobs (the relay's
    /// messages are capped at 1 MiB); a relay-only device ignores images.
    fn images_on(&self) -> bool {
        self.images && self.mode.gdrive()
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransportStatus {
    pub name: &'static str,
    pub connected: bool,
    pub last_sync_at: Option<i64>,
    pub error: Option<String>,
    /// Image (blob) failures, e.g. a blob that failed to decrypt. Kept apart
    /// from `error` because every receive round resets `error`, which made
    /// this message flash for one poll and vanish. Sticky until sync restarts;
    /// shown through `error` by `status()` when there is no other error.
    #[serde(skip)]
    pub blob_error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    pub mode: SyncMode,
    /// Short code derived from the group; equal on devices that will sync.
    pub fingerprint: Option<String>,
    /// Where the key is stored: "keychain" or "local" (plaintext in the DB).
    pub key_store: Option<&'static str>,
    /// "code" (a sync code) or "passphrase" (legacy, before 0.1.4); `None`
    /// before sync is set up.
    pub key_kind: Option<&'static str>,
    pub pending: u64,
    pub transports: Vec<TransportStatus>,
    pub error: Option<String>,
    /// This build has a Google OAuth client (PASTETENSE_GOOGLE_CLIENT_ID).
    pub drive_available: bool,
    /// A Google refresh token is stored.
    pub drive_logged_in: bool,
}

struct Ctx {
    db: Db,
    keys: Keys,
    device: String,
    outbox: watch::Sender<u64>,
    status: Arc<Mutex<SyncStatus>>,
    on_change: OnChange,
    /// Transports running in this configuration (outbox is trimmed to the slowest).
    active: Vec<&'static str>,
    /// Where downloaded images are stored (`None`: images are not synced here).
    images: Option<Arc<ImageStore>>,
    /// Image sync is on (see `SyncConfig::images_on`).
    images_on: bool,
}

pub struct SyncHandle {
    db: Db,
    on_change: OnChange,
    outbox: watch::Sender<u64>,
    status: Arc<Mutex<SyncStatus>>,
    keys: Mutex<Option<(Keys, &'static str)>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    drive_opts: gdrive::Options,
    login_cancel: Mutex<Option<oneshot::Sender<()>>>,
    images: Option<Arc<ImageStore>>,
    /// Where the sync secret is kept (the OS keychain; a fake one in tests).
    secrets: Arc<dyn SecretStore>,
    #[cfg(test)]
    fake_drive: Option<gdrive::fake::FakeDrive>,
}

// ---------------------------------------------------------------- Google token storage

/// Refresh token: OS keychain, or (Linux dev builds) the local DB like the master key.
/// `gdrive_login` is a non-secret marker so status never touches the keychain.
fn load_drive_token(db: &Db) -> Result<Option<String>, String> {
    let marker = store::meta(&lock(db), "gdrive_login").map_err(|e| e.to_string())?;
    if marker.as_deref() != Some("1") {
        return Ok(None);
    }
    if let Some(t) = crypto::keystore::load_secret(DRIVE_ACCOUNT)? {
        return Ok(Some(t));
    }
    store::meta(&lock(db), "gdrive_refresh").map_err(|e| e.to_string())
}

fn save_drive_token(db: &Db, token: &str) -> Result<(), String> {
    let in_keychain = crypto::keystore::save_secret(DRIVE_ACCOUNT, token)?;
    let conn = lock(db);
    let res = if in_keychain {
        store::del_meta(&conn, "gdrive_refresh")
    } else {
        // TODO: plaintext fallback, as for the master key (Linux dev builds only).
        store::set_meta(&conn, "gdrive_refresh", token)
    };
    res.and_then(|_| store::set_meta(&conn, "gdrive_login", "1"))
        .map_err(|e| e.to_string())
}

fn clear_drive_token(db: &Db) -> Result<(), String> {
    let keychain = crypto::keystore::delete_secret(DRIVE_ACCOUNT);
    let conn = lock(db);
    store::del_meta(&conn, "gdrive_refresh")
        .and_then(|_| store::del_meta(&conn, "gdrive_login"))
        .map_err(|e| e.to_string())?;
    keychain
}

impl SyncHandle {
    pub fn new(db: Db, on_change: OnChange) -> Self {
        Self {
            db,
            on_change,
            outbox: watch::channel(0).0,
            status: Arc::default(),
            keys: Mutex::new(None),
            tasks: Mutex::new(Vec::new()),
            drive_opts: gdrive::Options::default(),
            login_cancel: Mutex::new(None),
            images: None,
            secrets: Arc::new(crypto::keystore::OsKeychain),
            #[cfg(test)]
            fake_drive: None,
        }
    }

    /// The image store downloaded images are written to (image sync).
    pub fn with_images(mut self, store: Arc<ImageStore>) -> Self {
        self.images = Some(store);
        self
    }

    /// A new sign-in; cancels one still waiting. Resolves when cancelled.
    pub fn begin_login(&self) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        if let Some(prev) = lock(&self.login_cancel).replace(tx) {
            let _ = prev.send(());
        }
        rx
    }

    pub fn cancel_login(&self) {
        if let Some(tx) = lock(&self.login_cancel).take() {
            let _ = tx.send(());
        }
    }

    pub fn finish_login(&self, refresh_token: &str) -> Result<(), String> {
        lock(&self.login_cancel).take();
        save_drive_token(&self.db, refresh_token)
    }

    /// Forget the Google sign-in. Returns the refresh token so it can be revoked.
    pub fn logout_drive(&self) -> Result<Option<String>, String> {
        let token = load_drive_token(&self.db).unwrap_or(None);
        clear_drive_token(&self.db)?;
        Ok(token)
    }

    /// Wake transports after local ops were queued.
    pub fn poke(&self) {
        self.outbox.send_modify(|v| *v = v.wrapping_add(1));
    }

    pub fn status(&self) -> SyncStatus {
        let mut s = lock(&self.status).clone();
        for t in &mut s.transports {
            if t.error.is_none() {
                t.error.clone_from(&t.blob_error);
            }
        }
        let conn = lock(&self.db);
        if let Ok(n) = store::outbox_len(&conn) {
            s.pending = n;
        }
        s.drive_available = oauth::client().is_some() || cfg!(test);
        s.drive_logged_in = store::meta(&conn, "gdrive_login")
            .ok()
            .flatten()
            .is_some_and(|v| v == "1");
        s
    }

    /// A secret from the keychain, or (no keychain: Linux dev builds) the DB.
    fn load_secret(
        &self,
        account: &str,
        meta_key: &str,
    ) -> Result<Option<(Zeroizing<String>, &'static str)>, String> {
        if let Some(v) = self.secrets.load(account)? {
            return Ok(Some((Zeroizing::new(v), "keychain")));
        }
        let local = store::meta(&lock(&self.db), meta_key).map_err(|e| e.to_string())?;
        Ok(local.map(|v| (Zeroizing::new(v), "local")))
    }

    fn load_keys(&self) -> Result<Option<(Keys, &'static str)>, String> {
        if let Some(k) = lock(&self.keys).clone() {
            return Ok(Some(k));
        }
        let kind = store::meta(&lock(&self.db), "key_kind").map_err(|e| e.to_string())?;
        let loaded = if kind.as_deref() == Some("code") {
            match self.load_secret(keystore::CODE, "code_secret")? {
                Some((hex, place)) => {
                    let secret = Zeroizing::new(crypto::parse_secret(&hex)?);
                    Some((Keys::from_master(&crypto::code_master(&secret)), place))
                }
                None => None,
            }
        } else {
            // Legacy: the master derived from a passphrase.
            match self.load_secret(keystore::MASTER, "master")? {
                Some((hex, place)) => {
                    Some((Keys::from_master(&crypto::parse_master(&hex)?), place))
                }
                None => None,
            }
        };
        // Keys must belong to the group the local state was built for.
        if let Some((k, _)) = &loaded {
            let group = store::group_id(&lock(&self.db)).map_err(|e| e.to_string())?;
            if group.as_deref() != Some(k.group_id.as_str()) {
                return Ok(None);
            }
        }
        lock(&self.keys).clone_from(&loaded);
        Ok(loaded)
    }

    /// Join the group of a sync code (a new one, or one pasted from another
    /// device). The secret goes to the keychain (never the DB where there is
    /// one); a legacy passphrase key is dropped. Switching to a different
    /// group resets the merge state for the new group. Returns the fingerprint.
    pub fn set_code(&self, secret: &crypto::CodeSecret) -> Result<String, String> {
        // Running transports belong to the previous group.
        self.stop();
        let keys = Keys::from_master(&crypto::code_master(secret));
        let hex_secret = Zeroizing::new(hex::encode(secret));
        let in_keychain = self.secrets.save(keystore::CODE, &hex_secret)?;
        let kind = if in_keychain { "keychain" } else { "local" };
        {
            let conn = lock(&self.db);
            let res = if in_keychain {
                store::del_meta(&conn, "code_secret")
            } else {
                // TODO: plaintext fallback (platforms without a supported OS keychain;
                // only Linux dev builds, where the history key is a plaintext file too).
                store::set_meta(&conn, "code_secret", &hex_secret)
            };
            res.and_then(|_| store::del_meta(&conn, "master"))
                .and_then(|_| store::set_group(&conn, &keys.group_id))
                .and_then(|_| store::set_meta(&conn, "fingerprint", &keys.fingerprint()))
                .and_then(|_| store::set_meta(&conn, "key_store", kind))
                .and_then(|_| store::set_meta(&conn, "key_kind", "code"))
                .map_err(|e| e.to_string())?;
        }
        if let Err(e) = self.secrets.delete(keystore::MASTER) {
            eprintln!("pastetense: sync: legacy key not removed: {e}");
        }
        let fp = keys.fingerprint();
        *lock(&self.keys) = Some((keys, kind));
        Ok(fp)
    }

    /// The sync code of this device's group, to show or copy (only for a
    /// group set up with a code).
    pub fn code(&self) -> Result<Zeroizing<String>, String> {
        let kind = store::meta(&lock(&self.db), "key_kind").map_err(|e| e.to_string())?;
        if kind.as_deref() != Some("code") {
            return Err("同期コードが設定されていません".into());
        }
        let (hex, _) = self
            .load_secret(keystore::CODE, "code_secret")?
            .ok_or("同期コードが見つかりません")?;
        let secret = Zeroizing::new(crypto::parse_secret(&hex)?);
        Ok(Zeroizing::new(crypto::format_code(&secret)))
    }

    fn stop(&self) {
        for t in lock(&self.tasks).drain(..) {
            t.abort();
        }
    }

    /// Delete every pastetense file on Drive (all groups and devices: batches,
    /// snapshots, image blobs), then reset this device's Drive bookkeeping and
    /// restart sync for `cfg`, which uploads this device's state again if sync
    /// stays on. Needs a Google sign-in. Returns how many files were deleted.
    pub async fn wipe_drive(&self, cfg: &SyncConfig) -> Result<usize, String> {
        // Running transports would re-upload while the files are being deleted.
        self.stop();
        let result = match self.drive_api() {
            Ok(AnyDrive::Google(api)) => gdrive::wipe(&api).await,
            #[cfg(test)]
            Ok(AnyDrive::Fake(api)) => gdrive::wipe(&api).await,
            Err(e) => Err(e),
        };
        if result.is_ok() {
            let reset = store::reset_drive_state(&lock(&self.db), gdrive::NAME);
            if let Err(e) = reset {
                self.restart(cfg);
                return Err(e.to_string());
            }
        }
        self.restart(cfg);
        result
    }

    /// (Re)start sync for `cfg`. Cheap to call when nothing changed.
    pub fn restart(&self, cfg: &SyncConfig) {
        self.stop();
        let mut status = SyncStatus {
            mode: cfg.mode,
            ..Default::default()
        };
        let result = self.start(cfg, &mut status);
        if let Err(e) = result {
            status.error = Some(e);
        }
        *lock(&self.status) = status;
        self.poke();
    }

    fn start(&self, cfg: &SyncConfig, status: &mut SyncStatus) -> Result<(), String> {
        let err = |e: rusqlite::Error| e.to_string();
        {
            // Non-secret display info: avoids touching the keychain while sync is off.
            let conn = lock(&self.db);
            status.fingerprint = store::meta(&conn, "fingerprint").map_err(err)?;
            status.key_store = match store::meta(&conn, "key_store").map_err(err)?.as_deref() {
                Some("keychain") => Some("keychain"),
                Some("local") => Some("local"),
                _ => None,
            };
            if status.fingerprint.is_some() {
                let kind = store::meta(&conn, "key_kind").map_err(err)?;
                status.key_kind = Some(if kind.as_deref() == Some("code") {
                    "code"
                } else {
                    "passphrase"
                });
            }
        }
        store::set_emitting_images(&lock(&self.db), cfg.images_on()).map_err(err)?;
        if cfg.mode == SyncMode::Off {
            store::set_emitting(&lock(&self.db), false).map_err(err)?;
            return Ok(());
        }
        let Some((keys, _)) = self.load_keys()? else {
            store::set_emitting(&lock(&self.db), false).map_err(err)?;
            return Err("同期コードが未設定です".into());
        };

        let (device, snapshot) = {
            let conn = lock(&self.db);
            store::set_emitting(&conn, true).map_err(err)?;
            store::reconcile(&conn).map_err(err)?;
            let device = store::device_id(&conn).map_err(err)?;
            let trimmed = store::trimmed(&conn).map_err(err)?;
            let mut lagging = false;
            for (on, name) in [
                (cfg.mode.gdrive(), gdrive::NAME),
                (cfg.mode.relay(), "relay"),
            ] {
                lagging |= on && store::pushed(&conn, name).map_err(err)? < trimmed;
            }
            // A transport missed ops that were already trimmed: re-send state.
            let snapshot = if lagging {
                store::queue_snapshot_range(&conn).map_err(err)?
            } else {
                None
            };
            (device, snapshot)
        };

        let mut tasks = lock(&self.tasks);
        let mut errors = Vec::new();
        let mut active = Vec::new();
        let mut drive_api = None;
        if cfg.mode.gdrive() {
            let mut st = TransportStatus {
                name: gdrive::NAME,
                ..Default::default()
            };
            match self.drive_api() {
                Ok(api) => {
                    active.push(gdrive::NAME);
                    drive_api = Some(api);
                }
                // Not signed in: shown on the Drive line, the relay keeps working.
                Err(e) => st.error = Some(e),
            }
            status.transports.push(st);
        }
        let mut relay = None;
        if cfg.mode.relay() {
            status.transports.push(TransportStatus {
                name: "relay",
                ..Default::default()
            });
            let ckpt = store::checkpoint(&lock(&self.db), "relay").map_err(err)?;
            match RelayTransport::new(
                &cfg.relay_url,
                &keys.group_id,
                &device,
                keys.room_auth_hex(),
                ckpt,
            ) {
                Ok(t) => {
                    active.push("relay");
                    relay = Some(t);
                }
                Err(e) => errors.push(e),
            }
        }
        let ctx = Arc::new(Ctx {
            db: self.db.clone(),
            keys: keys.clone(),
            device: device.clone(),
            outbox: self.outbox.clone(),
            status: self.status.clone(),
            on_change: self.on_change.clone(),
            active,
            images: self.images.clone(),
            images_on: cfg.images_on(),
        });
        if let Some(api) = drive_api {
            let ckpt = store::checkpoint(&lock(&self.db), gdrive::NAME).map_err(err)?;
            let db = self.db.clone();
            let seen: gdrive::Seen =
                Arc::new(move |d: &str| store::seen(&lock(&db), d).unwrap_or(0));
            let new = DriveStart {
                ctx: ctx.clone(),
                group: &keys.group_id,
                device: &device,
                seen,
                ckpt,
                opts: self.drive_opts,
                snapshot,
            };
            tasks.push(match api {
                AnyDrive::Google(api) => new.spawn(api),
                #[cfg(test)]
                AnyDrive::Fake(api) => new.spawn(api),
            });
        }
        if let Some(t) = relay {
            tasks.push(tauri::async_runtime::spawn(drive(ctx.clone(), t)));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join(" / "))
        }
    }

    fn drive_api(&self) -> Result<AnyDrive, String> {
        #[cfg(test)]
        if let Some(fake) = &self.fake_drive {
            return Ok(AnyDrive::Fake(fake.clone()));
        }
        let client = oauth::client().ok_or("このビルドでは Google Drive を使えません")?;
        let token = load_drive_token(&self.db)?.ok_or(gdrive::LOGIN_REQUIRED)?;
        let db = self.db.clone();
        let auth = Arc::new(DriveAuth::new(
            Some(token),
            Box::new(move |t: Option<&str>| {
                let res = match t {
                    Some(t) => save_drive_token(&db, t),
                    None => clear_drive_token(&db),
                };
                if let Err(e) = res {
                    eprintln!("pastetense: drive token: {e}");
                }
            }),
        ));
        let http = Arc::new(http::ReqwestHttp::new()?);
        Ok(AnyDrive::Google(GoogleDrive::new(http, client, auth)))
    }

    #[cfg(test)]
    fn with_secrets(mut self, secrets: Arc<dyn SecretStore>) -> Self {
        self.secrets = secrets;
        self
    }

    #[cfg(test)]
    fn with_fake_drive(mut self, drive: gdrive::fake::FakeDrive, opts: gdrive::Options) -> Self {
        self.fake_drive = Some(drive);
        self.drive_opts = opts;
        self
    }
}

struct DriveStart<'a> {
    ctx: Arc<Ctx>,
    group: &'a str,
    device: &'a str,
    seen: gdrive::Seen,
    ckpt: Option<String>,
    opts: gdrive::Options,
    snapshot: Option<(u64, u64)>,
}

impl DriveStart<'_> {
    fn spawn<A: DriveApi>(self, api: A) -> JoinHandle<()> {
        let mut t = GDriveTransport::new(
            api,
            self.group,
            self.device,
            self.seen,
            self.ckpt,
            self.opts,
        );
        t.snapshot_queued(self.snapshot);
        tauri::async_runtime::spawn(drive(self.ctx, t))
    }
}

enum AnyDrive {
    Google(GoogleDrive<http::ReqwestHttp>),
    #[cfg(test)]
    Fake(gdrive::fake::FakeDrive),
}

impl Drop for SyncHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Ctx {
    fn update(&self, name: &str, f: impl FnOnce(&mut TransportStatus)) {
        let mut s = lock(&self.status);
        if let Some(t) = s.transports.iter_mut().find(|t| t.name == name) {
            f(t);
        }
    }

    /// Push everything this transport has not pushed yet.
    async fn push_pending<T: Transport>(&self, t: &mut T) -> Result<(), String> {
        let name = t.name();
        loop {
            let batch = {
                let conn = lock(&self.db);
                let after = store::pushed(&conn, name).map_err(|e| e.to_string())?;
                store::outbox_after(&conn, after, PUSH_BATCH_BYTES).map_err(|e| e.to_string())?
            };
            let Some(last) = batch.last().map(|(seq, _)| *seq) else {
                return Ok(());
            };
            let envelopes = batch
                .iter()
                .map(|(seq, op)| self.keys.seal(&self.device, *seq, op))
                .collect::<Result<Vec<_>, _>>()?;
            drop(batch);
            t.push(envelopes).await?;
            let conn = lock(&self.db);
            store::set_pushed(&conn, name, last).map_err(|e| e.to_string())?;
            let mut slowest = u64::MAX;
            for n in &self.active {
                slowest = slowest.min(store::pushed(&conn, n).map_err(|e| e.to_string())?);
            }
            store::trim_outbox(&conn, slowest).map_err(|e| e.to_string())?;
            drop(conn);
            self.update(name, |s| {
                s.last_sync_at = Some(store::now_ms());
                s.error = None;
            });
        }
    }

    /// Apply a batch. Returns the outbox range of a snapshot queued on request.
    fn apply_incoming(&self, name: &str, inc: Incoming) -> Result<Option<(u64, u64)>, String> {
        let err = |e: rusqlite::Error| e.to_string();
        let mut changed = false;
        let mut bad = 0usize;
        let mut snapshot = None;
        {
            let conn = lock(&self.db);
            let max_items = db::load_settings(&conn).map_err(err)?.max_items;
            for env in &inc.envelopes {
                if env.d == self.device || env.s <= store::seen(&conn, &env.d).map_err(err)? {
                    continue;
                }
                match self.keys.open(env) {
                    Ok(op) => changed |= store::apply_remote(&conn, &op, max_items).map_err(err)?,
                    Err(_) => bad += 1,
                }
                store::set_seen(&conn, &env.d, env.s).map_err(err)?;
            }
            if let Some(c) = &inc.checkpoint {
                store::set_checkpoint(&conn, name, c).map_err(err)?;
            }
            if changed {
                // Remote deletes may have removed image rows: drop their files.
                if let Some(images) = &self.images {
                    images.sweep(&conn).map_err(err)?;
                }
            }
            if inc.resync_requested {
                snapshot = store::queue_snapshot_range(&conn).map_err(err)?;
            }
        }
        if snapshot.is_some() {
            self.outbox.send_modify(|v| *v = v.wrapping_add(1));
        }
        if changed {
            (self.on_change)();
        }
        let received = !inc.envelopes.is_empty();
        self.update(name, |s| {
            if inc.connected {
                s.connected = true;
            }
            if received || inc.synced {
                s.last_sync_at = Some(store::now_ms());
            }
            s.error = (bad > 0).then(|| format!("{bad} 件を復号できませんでした"));
        });
        Ok(snapshot)
    }
}

impl Ctx {
    /// Upload the blobs of local images queued for sync (before their ops are
    /// pushed, so peers can fetch them as soon as they see the op).
    async fn upload_blobs<T: Transport>(&self, t: &mut T) -> Result<(), String> {
        let err = |e: rusqlite::Error| e.to_string();
        let Some(images) = self.images.as_ref().filter(|_| self.images_on) else {
            return Ok(());
        };
        let uids = store::blob_uploads(&lock(&self.db), BLOBS_PER_TURN).map_err(err)?;
        for uid in uids {
            let png = match images.read_png(&uid) {
                Ok(png) if png.len() <= store::SYNC_MAX_IMAGE_BYTES => png,
                // Gone locally (deleted, pruned) or too large: nothing to share.
                _ => {
                    store::drop_upload(&lock(&self.db), &uid).map_err(err)?;
                    continue;
                }
            };
            let blob = self.keys.blob_id(&uid);
            let sealed = self.keys.seal_blob(&blob, &png)?;
            drop(png);
            let created = t.put_blob(&blob, sealed).await?;
            store::blob_uploaded(&lock(&self.db), &uid, &blob, created).map_err(err)?;
        }
        Ok(())
    }

    /// Delete blobs this device uploaded whose image is deleted everywhere
    /// (tombstoned). Best effort: retried on the next turn.
    async fn collect_blobs<T: Transport>(&self, t: &mut T) -> Result<(), String> {
        let dead = store::dead_owned_blobs(&lock(&self.db)).map_err(|e| e.to_string())?;
        for (_, blob) in dead {
            t.delete_blob(&blob).await?;
            store::forget_owned(&lock(&self.db), &blob).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Download, check and store remote images whose ops arrived.
    async fn fetch_images<T: Transport>(&self, t: &mut T) -> Result<(), String> {
        let err = |e: rusqlite::Error| e.to_string();
        let Some(images) = self.images.as_ref().filter(|_| self.images_on) else {
            return Ok(());
        };
        let now = store::now_ms();
        let pending = store::pending_images(&lock(&self.db), BLOBS_PER_TURN, now).map_err(err)?;
        let (mut added, mut bad) = (false, 0usize);
        for p in pending {
            let blob = self.keys.blob_id(&p.uid);
            let Some(sealed) = t.get_blob(&blob).await? else {
                // Not uploaded yet (or deleted meanwhile): back off and retry.
                store::pending_failed(&lock(&self.db), &p.uid, now).map_err(err)?;
                continue;
            };
            let keys = self.keys.clone();
            let uid = p.uid.clone();
            // Decrypting, decoding and thumbnailing are CPU work: off the async workers.
            let prepared = tauri::async_runtime::spawn_blocking(move || {
                open_image_blob(&keys, &blob, &uid, &sealed)
            })
            .await
            .map_err(|e| e.to_string())?;
            let conn = lock(&self.db);
            let enc = match prepared {
                Ok(enc) => enc,
                Err(_) => {
                    bad += 1;
                    store::drop_pending(&conn, &p.uid).map_err(err)?;
                    continue;
                }
            };
            // Files first (sealed with the local at-rest key), then the row.
            images.write(&p.uid, &enc).map_err(|e| e.to_string())?;
            let max_items = db::load_settings(&conn).map_err(err)?.max_items;
            let inserted =
                store::insert_fetched(&conn, &p.uid, p.w, p.h, enc.png.len() as i64, max_items)
                    .map_err(err)?;
            if !inserted {
                db::trash_image_key(&conn, &p.uid).map_err(err)?;
            }
            images.sweep(&conn).map_err(err)?;
            added |= inserted;
        }
        if added {
            (self.on_change)();
        }
        if bad > 0 {
            return Err(format!("画像 {bad} 件を復号できませんでした"));
        }
        Ok(())
    }

    /// Image work of a blob-capable transport (Drive), around its pushes.
    async fn blob_turn<T: Transport>(&self, t: &mut T, before_push: bool) {
        if !t.blobs() || self.images.is_none() {
            return;
        }
        let res = if before_push {
            self.upload_blobs(t).await
        } else {
            match self.collect_blobs(t).await {
                Ok(()) => self.fetch_images(t).await,
                Err(e) => Err(e),
            }
        };
        if let Err(e) = res {
            self.update(t.name(), |s| s.blob_error = Some(e));
        }
    }
}

/// Decrypts a blob and checks it is the image its op named (content key),
/// then encodes the files to store (thumbnail included).
fn open_image_blob(
    keys: &Keys,
    blob: &str,
    uid: &str,
    sealed: &[u8],
) -> Result<images::Encoded, String> {
    if sealed.len() > store::SYNC_MAX_IMAGE_BYTES + 1024 {
        return Err("blob too large".into());
    }
    let png = keys.open_blob(blob, sealed)?;
    match images::decode_png(&png) {
        images::Prepared::Image(mut d) if d.key == uid => {
            d.source_png = Some(png);
            images::encode(d).map_err(|e| e.to_string())
        }
        _ => Err("blob is not the expected image".into()),
    }
}

/// One transport's loop: push pending ops, then wait for local changes or
/// incoming envelopes. Idle cost: a sleeping task (Drive: one changes request
/// every 8 s, every 60 s when idle; relay: one ping frame every 45 s).
async fn drive<T: Transport>(ctx: Arc<Ctx>, mut t: T) {
    let name = t.name();
    let mut outbox = ctx.outbox.subscribe();
    loop {
        ctx.blob_turn(&mut t, true).await;
        if let Err(e) = ctx.push_pending(&mut t).await {
            // "Not connected" is expected while reconnecting; keep the real cause visible.
            if e != relay::NOT_CONNECTED {
                ctx.update(name, |s| s.error = Some(e));
            }
        }
        ctx.blob_turn(&mut t, false).await;
        tokio::select! {
            changed = outbox.changed() => {
                if changed.is_err() {
                    return;
                }
                let debounce = t.push_debounce();
                if !debounce.is_zero() {
                    tokio::time::sleep(debounce).await;
                }
            }
            inc = t.recv() => match inc {
                Ok(inc) => {
                    let resync = inc.resync_requested;
                    match ctx.apply_incoming(name, inc) {
                        Ok(snapshot) if resync => t.snapshot_queued(snapshot),
                        Ok(_) => {}
                        Err(e) => ctx.update(name, |s| s.error = Some(e)),
                    }
                }
                Err(e) => ctx.update(name, |s| {
                    s.connected = false;
                    s.error = Some(e);
                }),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::db::{list, open_in_memory, save, toggle_pin};
    use crypto::keystore::{MemKeychain, NoKeychain};
    use gdrive::fake::FakeDrive;

    struct Device {
        db: Db,
        sync: SyncHandle,
        /// This device's (fake) keychain.
        keychain: Arc<MemKeychain>,
        changes: Arc<AtomicUsize>,
        /// Image store (image sync tests) and its temp dir.
        images: Option<(Arc<ImageStore>, tempfile::TempDir)>,
    }

    fn fast() -> gdrive::Options {
        gdrive::Options {
            poll: Duration::from_millis(50),
            idle_poll: Duration::from_millis(200),
            idle_after: 20,
            gap_wait: Duration::from_millis(500),
            compact_at: 50,
            debounce: Duration::from_millis(10),
        }
    }

    impl Device {
        fn new(master: &crypto::Master, cfg: &SyncConfig, drive: &FakeDrive) -> Self {
            Self::with_opts(master, cfg, drive, fast())
        }

        fn with_opts(
            master: &crypto::Master,
            cfg: &SyncConfig,
            drive: &FakeDrive,
            opts: gdrive::Options,
        ) -> Self {
            Self::build(master, cfg, drive, opts, false)
        }

        /// A device with an image store in a temp dir (image sync).
        fn with_images(master: &crypto::Master, cfg: &SyncConfig, drive: &FakeDrive) -> Self {
            Self::build(master, cfg, drive, fast(), true)
        }

        /// A device that joined with a sync code (keychain: in memory).
        fn with_code(secret: &crypto::CodeSecret, cfg: &SyncConfig, drive: &FakeDrive) -> Self {
            let d = Self::bare(cfg, drive, fast(), false);
            d.sync.set_code(secret).unwrap();
            d.sync.restart(cfg);
            d
        }

        /// A device whose sync is not set up yet.
        fn bare(
            cfg: &SyncConfig,
            drive: &FakeDrive,
            opts: gdrive::Options,
            with_images: bool,
        ) -> Self {
            let db: Db = Arc::new(Mutex::new(open_in_memory().unwrap()));
            let changes = Arc::new(AtomicUsize::new(0));
            let c = changes.clone();
            let keychain = Arc::new(MemKeychain::default());
            let mut sync = SyncHandle::new(
                db.clone(),
                Arc::new(move || {
                    c.fetch_add(1, Ordering::SeqCst);
                }),
            )
            .with_fake_drive(drive.clone(), opts)
            .with_secrets(keychain.clone());
            let images = with_images.then(|| {
                let dir = tempfile::tempdir().unwrap();
                let store = Arc::new(crate::images::tests::store_in(dir.path()));
                (store, dir)
            });
            if let Some((store, _)) = &images {
                sync = sync.with_images(store.clone());
            }
            sync.restart(cfg);
            Self {
                db,
                sync,
                keychain,
                changes,
                images,
            }
        }

        /// A device set up before 0.1.4 with a passphrase (legacy master key),
        /// stored as the Linux fallback does (in the DB).
        fn build(
            master: &crypto::Master,
            cfg: &SyncConfig,
            drive: &FakeDrive,
            opts: gdrive::Options,
            with_images: bool,
        ) -> Self {
            let d = Self::bare(&SyncConfig::default(), drive, opts, with_images);
            {
                let conn = lock(&d.db);
                let keys = Keys::from_master(master);
                store::set_meta(&conn, "master", &hex::encode(master)).unwrap();
                store::set_group(&conn, &keys.group_id).unwrap();
                store::set_meta(&conn, "fingerprint", &keys.fingerprint()).unwrap();
                store::set_meta(&conn, "key_store", "local").unwrap();
            }
            d.sync.restart(cfg);
            d
        }

        /// A legacy device whose master key is in the (fake) OS keychain, as on macOS / Windows.
        fn legacy_in_keychain(
            master: &crypto::Master,
            cfg: &SyncConfig,
            drive: &FakeDrive,
        ) -> Self {
            let d = Self::bare(&SyncConfig::default(), drive, fast(), false);
            d.keychain
                .save(crypto::keystore::MASTER, &hex::encode(master))
                .unwrap();
            {
                let conn = lock(&d.db);
                let keys = Keys::from_master(master);
                store::set_group(&conn, &keys.group_id).unwrap();
                store::set_meta(&conn, "fingerprint", &keys.fingerprint()).unwrap();
                store::set_meta(&conn, "key_store", "keychain").unwrap();
            }
            d.sync.restart(cfg);
            d
        }

        fn store(&self) -> &ImageStore {
            &self.images.as_ref().expect("device without images").0
        }

        /// Copies an image as the watcher does (files, row, sync op). Returns its key.
        fn copy_image(&self, img: &image::RgbaImage) -> String {
            let png = crate::images::tests::png_of(img);
            let images::Prepared::Image(d) = images::prepare(images::ClipImage::Png(png)) else {
                panic!("not an image");
            };
            let key = d.key.clone();
            let gate = Mutex::new(crate::watcher::HoleGate::default());
            crate::watcher::store_image(&self.db, self.store(), &gate, d, 100, store::now_ms())
                .unwrap();
            self.sync.poke();
            key
        }

        /// (image key, pinned) of the image rows, newest first.
        fn image_view(&self) -> Vec<(String, bool)> {
            list(&lock(&self.db), "", 100)
                .unwrap()
                .into_iter()
                .filter_map(|i| {
                    let key = i
                        .image?
                        .thumb_url
                        .rsplit('/')
                        .next()?
                        .strip_suffix(".thumb.png")?
                        .to_string();
                    Some((key, i.pinned))
                })
                .collect()
        }

        fn image_files(&self) -> Vec<String> {
            let mut v: Vec<String> =
                std::fs::read_dir(self.images.as_ref().unwrap().1.path().join("images"))
                    .unwrap()
                    .map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect();
            v.sort();
            v
        }

        fn copy(&self, text: &str) {
            let conn = lock(&self.db);
            save(&conn, text, store::now_ms()).unwrap();
            store::record_add(&conn, text, store::now_ms()).unwrap();
            drop(conn);
            self.sync.poke();
        }

        fn view(&self) -> Vec<(String, bool)> {
            list(&lock(&self.db), "", 100)
                .unwrap()
                .into_iter()
                .map(|i| (i.preview, i.pinned))
                .collect()
        }

        fn id_of(&self, text: &str) -> i64 {
            list(&lock(&self.db), text, 1).unwrap()[0].id
        }
    }

    fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "timed out: {what}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn scenario(a: &Device, b: &Device) {
        a.copy("hello from A");
        wait_until("B sees A's copy", || {
            b.view() == [("hello from A".to_string(), false)]
        });
        assert!(
            b.changes.load(Ordering::SeqCst) > 0,
            "UI refresh event fired"
        );

        // Pin on B → A.
        {
            let id = b.id_of("hello from A");
            let conn = lock(&b.db);
            toggle_pin(&conn, id).unwrap();
            store::record_pin(&conn, id, true).unwrap();
        }
        b.sync.poke();
        b.copy("日本語もOK");
        wait_until("A sees pin + B's copy", || {
            a.view() == b.view() && a.view().len() == 2
        });
        assert_eq!(a.view()[0], ("hello from A".to_string(), true));

        // Delete on A → B.
        {
            let id = a.id_of("日本語");
            let conn = lock(&a.db);
            store::record_delete(&conn, id).unwrap();
            db::delete(&conn, id).unwrap();
        }
        a.sync.poke();
        wait_until("B sees delete", || b.view().len() == 1);
        assert_eq!(a.view(), b.view());
    }

    fn drive_cfg() -> SyncConfig {
        SyncConfig {
            mode: SyncMode::Gdrive,
            relay_url: String::new(),
            images: false,
        }
    }

    #[test]
    fn two_devices_sync_through_google_drive() {
        let drive = FakeDrive::default();
        let cfg = drive_cfg();
        let master = [3u8; 32];
        let a = Device::new(&master, &cfg, &drive);
        let b = Device::new(&master, &cfg, &drive);
        scenario(&a, &b);

        // Drive only holds ciphertext, in files named after group / device / seqs.
        let group = Keys::from_master(&master).group_id;
        let files = drive.files();
        assert!(files.len() >= 2, "{}", files.len());
        for (meta, body) in &files {
            assert!(
                meta.name.starts_with(&format!("v1.{group}.")),
                "{}",
                meta.name
            );
            assert!(meta.name.ends_with(".bin"));
            let body = String::from_utf8_lossy(body);
            assert!(!body.contains("hello") && !body.contains("日本語"));
        }

        // A third device joining later catches up from the files.
        let c = Device::new(&master, &cfg, &drive);
        wait_until("C catches up", || c.view() == a.view());
        let st = c.sync.status();
        assert_eq!(
            st.fingerprint,
            Some(Keys::from_master(&master).fingerprint())
        );
        assert!(st.error.is_none(), "{st:?}");
        wait_until("C reports a completed poll", || {
            let t = &c.sync.status().transports[0];
            t.connected && t.last_sync_at.is_some() && t.error.is_none()
        });
        wait_until("outbox trimmed", || a.sync.status().pending == 0);
    }

    #[test]
    fn compaction_keeps_devices_converged() {
        let drive = FakeDrive::default();
        let cfg = drive_cfg();
        let master = [4u8; 32];
        let opts = gdrive::Options {
            compact_at: 3,
            ..fast()
        };
        let a = Device::with_opts(&master, &cfg, &drive, opts);
        let b = Device::with_opts(&master, &cfg, &drive, opts);
        let a_files = || {
            drive
                .files()
                .iter()
                .filter(|(m, _)| m.props["d"] == store::device_id(&lock(&a.db)).unwrap())
                .count()
        };
        for i in 0..12 {
            a.copy(&format!("item {i}"));
            // One file per copy (longer than the debounce).
            wait_until("pushed", || a.sync.status().pending == 0);
        }
        // Delete one, pin one: tombstones and pins survive compaction.
        {
            let conn = lock(&a.db);
            let id = list(&conn, "item 3", 1).unwrap()[0].id;
            store::record_delete(&conn, id).unwrap();
            db::delete(&conn, id).unwrap();
            let id = list(&conn, "item 5", 1).unwrap()[0].id;
            toggle_pin(&conn, id).unwrap();
            store::record_pin(&conn, id, true).unwrap();
        }
        a.sync.poke();
        wait_until("B converges", || {
            b.view() == a.view() && b.view().len() == 11
        });
        wait_until("A's old files are compacted away", || a_files() <= 6);

        // A late joiner only sees the compacted files and still converges.
        let c = Device::with_opts(&master, &cfg, &drive, opts);
        wait_until("C converges", || c.view() == a.view());
        assert_eq!(c.view()[0], ("item 5".to_string(), true));
    }

    #[test]
    fn signed_out_drive_reports_login_required() {
        let db: Db = Arc::new(Mutex::new(open_in_memory().unwrap()));
        let sync = SyncHandle::new(db.clone(), Arc::new(|| {}));
        {
            let conn = lock(&db);
            let keys = Keys::from_master(&[5u8; 32]);
            store::set_meta(&conn, "master", &hex::encode([5u8; 32])).unwrap();
            store::set_group(&conn, &keys.group_id).unwrap();
        }
        sync.restart(&drive_cfg());
        let st = sync.status();
        assert!(!st.drive_logged_in);
        // Without a client id built in, or without a sign-in: the Drive line says why.
        let err = st.transports[0].error.clone().unwrap();
        assert!(
            err == gdrive::LOGIN_REQUIRED || err.contains("Google Drive"),
            "{err}"
        );
        assert!(st.error.is_none());

        // Sign-in marker / token storage (Linux: local fallback).
        sync.finish_login("rt-1").unwrap();
        assert!(sync.status().drive_logged_in);
        assert_eq!(load_drive_token(&db).unwrap().as_deref(), Some("rt-1"));
        assert_eq!(sync.logout_drive().unwrap().as_deref(), Some("rt-1"));
        assert!(!sync.status().drive_logged_in);
        assert_eq!(load_drive_token(&db).unwrap(), None);
    }

    #[test]
    fn mode_migration() {
        assert_eq!(SyncMode::parse("folder"), SyncMode::Off);
        assert_eq!(SyncMode::parse("both"), SyncMode::GdriveRelay);
        for m in [
            SyncMode::Off,
            SyncMode::Gdrive,
            SyncMode::Relay,
            SyncMode::GdriveRelay,
        ] {
            assert_eq!(SyncMode::parse(m.as_str()), m);
            assert_eq!(
                serde_json::to_string(&m).unwrap(),
                format!("\"{}\"", m.as_str())
            );
        }
    }

    #[test]
    fn wrong_key_is_a_different_group() {
        let drive = FakeDrive::default();
        let cfg = drive_cfg();
        let a = Device::new(&[1u8; 32], &cfg, &drive);
        let b = Device::new(&[2u8; 32], &cfg, &drive);
        a.copy("secret");
        std::thread::sleep(Duration::from_millis(600));
        assert!(b.view().is_empty());
        assert_ne!(a.sync.status().fingerprint, b.sync.status().fingerprint);
    }

    #[test]
    fn off_mode_records_nothing() {
        let a = Device::new(&[1u8; 32], &SyncConfig::default(), &FakeDrive::default());
        a.copy("x");
        assert_eq!(a.sync.status().pending, 0);
        assert!(a.sync.status().transports.is_empty());
    }

    /// Needs a running relay, e.g. `pnpm --filter sync-relay dev` and
    /// `PASTETENSE_RELAY_URL=ws://127.0.0.1:8787 cargo test -- --ignored relay`.
    #[test]
    #[ignore]
    fn two_devices_sync_through_relay() {
        let Ok(url) = std::env::var("PASTETENSE_RELAY_URL") else {
            panic!("set PASTETENSE_RELAY_URL");
        };
        let cfg = SyncConfig {
            mode: SyncMode::Relay,
            relay_url: url,
            images: false,
        };
        // Random room per run.
        let mut master = [0u8; 32];
        getrandom::fill(&mut master).unwrap();
        let none = FakeDrive::default();
        let a = Device::new(&master, &cfg, &none);
        let b = Device::new(&master, &cfg, &none);
        let t0 = Instant::now();
        scenario(&a, &b);
        eprintln!("relay scenario converged in {:?}", t0.elapsed());
        let st = a.sync.status();
        assert!(st.transports[0].connected, "{st:?}");

        // Late joiner gets the backlog.
        let c = Device::new(&master, &cfg, &none);
        wait_until("C catches up via backlog", || c.view() == a.view());

        // Wrong room secret for an existing room is rejected.
        let other = Keys::from_master(&[9u8; 32]);
        let mut t = RelayTransport::new(
            &cfg.relay_url,
            &Keys::from_master(&master).group_id,
            "eeeeeeeeeeeeeeee",
            other.room_auth_hex(),
            None,
        )
        .unwrap();
        tauri::async_runtime::block_on(async {
            assert!(t.recv().await.unwrap().connected);
            let err = t.recv().await.unwrap_err();
            assert!(err.contains("auth"), "{err}");
        });
        eprintln!("bad room auth rejected");
    }

    /// Drive (fake) + relay at once (same ops arrive twice; dedupe by device seq).
    #[test]
    #[ignore]
    fn two_devices_sync_both() {
        let url = std::env::var("PASTETENSE_RELAY_URL").expect("set PASTETENSE_RELAY_URL");
        let cfg = SyncConfig {
            mode: SyncMode::GdriveRelay,
            relay_url: url,
            images: false,
        };
        let mut master = [0u8; 32];
        getrandom::fill(&mut master).unwrap();
        let drive = FakeDrive::default();
        let a = Device::new(&master, &cfg, &drive);
        let b = Device::new(&master, &cfg, &drive);
        scenario(&a, &b);
        wait_until("outbox trimmed after both transports pushed", || {
            a.sync.status().pending == 0 && b.sync.status().pending == 0
        });
        let st = a.sync.status();
        assert_eq!(st.transports.len(), 2);
        assert!(st.transports.iter().all(|t| t.error.is_none()), "{st:?}");
    }

    /// Reconnect after the relay restarts. Run with the relay up, then stop and
    /// restart it while the test waits:
    /// `PASTETENSE_RELAY_URL=ws://127.0.0.1:8787 cargo test -- --ignored relay_reconnect`.
    #[test]
    #[ignore]
    fn relay_reconnect() {
        let url = std::env::var("PASTETENSE_RELAY_URL").expect("set PASTETENSE_RELAY_URL");
        let cfg = SyncConfig {
            mode: SyncMode::Relay,
            relay_url: url,
            images: false,
        };
        let mut master = [0u8; 32];
        getrandom::fill(&mut master).unwrap();
        let none = FakeDrive::default();
        let a = Device::new(&master, &cfg, &none);
        let b = Device::new(&master, &cfg, &none);
        a.copy("before restart");
        wait_until("first sync", || b.view().len() == 1);
        let connected = |d: &Device| d.sync.status().transports[0].connected;
        eprintln!("synced; stop and restart the relay now");
        let start = Instant::now();
        while connected(&a) {
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "relay never went down"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        eprintln!("disconnected: {:?}", a.sync.status().transports[0].error);
        a.copy("while down");
        while !(connected(&a) && connected(&b)) {
            assert!(
                start.elapsed() < Duration::from_secs(240),
                "never reconnected"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        eprintln!("reconnected after {:?}", start.elapsed());
        wait_until("op queued while down arrives", || b.view().len() == 2);
        eprintln!("converged: {:?}", b.view());
    }

    // ------------------------------------------------------------ image sync

    fn images_cfg(on: bool) -> SyncConfig {
        SyncConfig {
            images: on,
            ..drive_cfg()
        }
    }

    fn blob_files(drive: &FakeDrive) -> Vec<(gdrive::FileMeta, Vec<u8>)> {
        drive
            .files()
            .into_iter()
            .filter(|(m, _)| m.props.get("t").map(String::as_str) == Some("blob"))
            .collect()
    }

    #[test]
    fn two_devices_sync_an_image_through_drive() {
        let drive = FakeDrive::default();
        let master = [21u8; 32];
        let keys = Keys::from_master(&master);
        let cfg = images_cfg(true);
        let a = Device::with_images(&master, &cfg, &drive);
        let b = Device::with_images(&master, &cfg, &drive);
        let img = crate::images::tests::sample(300, 200, 1);
        let key = a.copy_image(&img);
        wait_until("B shows A's image", || {
            b.image_view() == [(key.clone(), false)]
        });

        // One blob, named by the keyed id, holding ciphertext only.
        let blobs = blob_files(&drive);
        assert_eq!(blobs.len(), 1);
        assert_eq!(
            blobs[0].0.name,
            gdrive::blob_name(&keys.group_id, &keys.blob_id(&key))
        );
        assert!(!blobs[0].0.name.contains(&key));
        assert!(!blobs[0].1.windows(4).any(|w| w == b"\x89PNG"));

        // B stored it like a local copy: sealed files, thumbnail, same pixels.
        assert_eq!(
            b.image_files(),
            [format!("{key}.png.enc"), format!("{key}.thumb.png.enc")]
        );
        let raw = std::fs::read(b.store().full_path(&key)).unwrap();
        assert!(image::load_from_memory(&raw).is_err(), "encrypted at rest");
        let png = b.store().read_png(&key).unwrap();
        let back = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(back, img);
        let thumb = b.store().serve_thumb(&format!("/{key}.thumb.png")).unwrap();
        let thumb = image::load_from_memory(&thumb).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (192, 128));
        let item = list(&lock(&b.db), "", 1).unwrap().remove(0);
        let info = item.image.unwrap();
        assert_eq!((info.width, info.height), (300, 200));
        assert_eq!(info.bytes, png.len() as i64);

        // B copies the same image: still one blob (B does not own it).
        b.copy_image(&img);
        wait_until("B's re-copy pushed", || b.sync.status().pending == 0);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(blob_files(&drive).len(), 1);

        // Pin on B reaches A.
        {
            let conn = lock(&b.db);
            let id = list(&conn, "", 1).unwrap()[0].id;
            toggle_pin(&conn, id).unwrap();
            store::record_pin(&conn, id, true).unwrap();
        }
        b.sync.poke();
        wait_until("A sees the pin", || a.image_view() == [(key.clone(), true)]);

        // Delete on A: B drops the row and its files; A, the uploader, deletes the blob.
        {
            let conn = lock(&a.db);
            let id = list(&conn, "", 1).unwrap()[0].id;
            store::record_delete(&conn, id).unwrap();
            db::delete(&conn, id).unwrap();
        }
        a.sync.poke();
        wait_until("B sees the delete", || b.image_view().is_empty());
        wait_until("B's files are gone", || b.image_files().is_empty());
        wait_until("blob collected", || blob_files(&drive).is_empty());

        // A late joiner gets the tombstone, never the blob.
        let c = Device::with_images(&master, &cfg, &drive);
        wait_until("C synced", || {
            c.sync.status().transports[0].last_sync_at.is_some()
        });
        assert!(c.image_view().is_empty());
    }

    #[test]
    fn late_joiner_fetches_images_from_a_compacted_state() {
        let drive = FakeDrive::default();
        let master = [22u8; 32];
        let cfg = images_cfg(true);
        let opts = gdrive::Options {
            compact_at: 2,
            ..fast()
        };
        let a = Device::build(&master, &cfg, &drive, opts, true);
        let mut keys = Vec::new();
        for i in 0..4u8 {
            keys.push(a.copy_image(&crate::images::tests::sample(20, 10, i)));
            wait_until("pushed", || a.sync.status().pending == 0);
        }
        a.copy("text too");
        wait_until("pushed", || a.sync.status().pending == 0);
        let c = Device::build(&master, &cfg, &drive, opts, true);
        wait_until("C has every image", || c.image_view().len() == 4);
        assert_eq!(c.view().len(), 5);
        assert_eq!(blob_files(&drive).len(), 4);
    }

    #[test]
    fn image_sync_off_sends_no_ops_or_blobs() {
        let drive = FakeDrive::default();
        let master = [23u8; 32];
        let a = Device::with_images(&master, &images_cfg(false), &drive);
        let b = Device::with_images(&master, &images_cfg(true), &drive);
        a.copy_image(&crate::images::tests::sample(40, 30, 3));
        assert_eq!(a.sync.status().pending, 0, "no op queued");
        a.copy("text still syncs");
        wait_until("B gets the text", || b.view().len() == 1);
        assert!(b.image_view().is_empty());
        assert!(blob_files(&drive).is_empty());

        // Relay-only mode: image sync needs Drive, so nothing is emitted either.
        let relay_only = SyncConfig {
            mode: SyncMode::Relay,
            relay_url: "ws://127.0.0.1:9".into(),
            images: true,
        };
        let r = Device::with_images(&master, &relay_only, &FakeDrive::default());
        r.copy_image(&crate::images::tests::sample(40, 30, 4));
        assert!(!store::is_emitting_images(&lock(&r.db)).unwrap());
        assert_eq!(
            store::outbox_len(&lock(&r.db)).unwrap(),
            0,
            "no image op for the relay"
        );
    }

    #[test]
    fn tampered_blob_is_rejected() {
        let drive = FakeDrive::default();
        let master = [24u8; 32];
        let cfg = images_cfg(true);
        let a = Device::with_images(&master, &cfg, &drive);
        a.copy_image(&crate::images::tests::sample(64, 64, 9));
        wait_until("blob uploaded", || {
            blob_files(&drive).len() == 1 && a.sync.status().pending == 0
        });
        let (meta, _) = blob_files(&drive).remove(0);
        drive.tamper(&meta.id);

        let b = Device::with_images(&master, &cfg, &drive);
        wait_until("B reports the bad blob", || {
            b.sync.status().transports[0]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("画像"))
        });
        assert!(b.image_view().is_empty());
        assert!(b.image_files().is_empty());
        let pending: i64 = lock(&b.db)
            .query_row("SELECT COUNT(*) FROM sync_image_pending", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pending, 0, "given up, not retried forever");
    }

    // ------------------------------------------------------------ Drive wipe

    #[test]
    fn wiping_drive_deletes_every_file_and_this_device_uploads_again() {
        let drive = FakeDrive::default();
        let master = [31u8; 32];
        let cfg = images_cfg(true);
        let a = Device::with_images(&master, &cfg, &drive);
        let b = Device::with_images(&master, &cfg, &drive);
        // Another group on the same Google account (another device, an old key).
        let other = Device::new(&[32u8; 32], &drive_cfg(), &drive);
        a.copy("from A");
        let key = a.copy_image(&crate::images::tests::sample(30, 20, 5));
        b.copy("from B");
        other.copy("other group");
        wait_until("A and B converged", || {
            a.view().len() == 3 && b.view() == a.view() && b.image_view().len() == 1
        });
        for d in [&a, &b, &other] {
            wait_until("pushed", || d.sync.status().pending == 0);
        }
        let device = |d: &Device| store::device_id(&lock(&d.db)).unwrap();
        let before: Vec<_> = drive.files().into_iter().map(|(m, _)| m).collect();
        for d in [&a, &b, &other] {
            assert!(before.iter().any(|m| m.props["d"] == device(d)));
        }
        assert_eq!(blob_files(&drive).len(), 1);
        // B and the other group's device stay quiet during the wipe.
        b.sync.stop();
        other.sync.stop();

        let n = tauri::async_runtime::block_on(a.sync.wipe_drive(&cfg)).unwrap();
        assert_eq!(n, before.len());
        let left: Vec<String> = drive.files().into_iter().map(|(m, _)| m.id).collect();
        assert!(
            before.iter().all(|m| !left.contains(&m.id)),
            "every earlier file is gone"
        );
        // A keeps syncing: it uploads its whole state again (a base file) and its image.
        wait_until("A re-uploaded its state and its image", || {
            let files = drive.files();
            files
                .iter()
                .any(|(m, _)| m.props.get("d") == Some(&device(&a)) && m.props.contains_key("b"))
                && blob_files(&drive).len() == 1
        });
        assert!(a.sync.status().transports[0].error.is_none());
        assert_eq!(a.view().len(), 3, "history kept");

        // A device joining now converges from what A uploaded, image included.
        let d = Device::with_images(&master, &cfg, &drive);
        wait_until("D converges", || {
            d.view() == a.view() && d.image_view() == [(key.clone(), false)]
        });

        // B (still in the group) keeps syncing both ways.
        b.sync.restart(&cfg);
        b.copy("after the wipe, from B");
        wait_until("A and D get B's copy", || {
            a.view().len() == 4 && d.view().len() == 4
        });
        a.copy("after the wipe, from A");
        wait_until("B gets A's copy", || {
            b.view().len() == 5 && b.view() == a.view()
        });
        wait_until("D converges again", || d.view() == a.view());
    }

    #[test]
    fn wiping_drive_needs_a_sign_in() {
        let db: Db = Arc::new(Mutex::new(open_in_memory().unwrap()));
        let sync = SyncHandle::new(db, Arc::new(|| {}));
        let err = tauri::async_runtime::block_on(sync.wipe_drive(&drive_cfg())).unwrap_err();
        assert!(
            err == gdrive::LOGIN_REQUIRED || err.contains("Google Drive"),
            "{err}"
        );
    }

    // ------------------------------------------------------------ sync codes

    #[test]
    fn two_devices_with_the_same_code_converge() {
        let drive = FakeDrive::default();
        let cfg = drive_cfg();
        let secret = crypto::new_code_secret().unwrap();
        let code = crypto::format_code(&secret);
        let a = Device::with_code(&secret, &cfg, &drive);
        // B pastes the code, typed sloppily.
        let pasted = crypto::parse_code(&format!(" {} ", code.to_lowercase())).unwrap();
        let b = Device::with_code(&pasted, &cfg, &drive);
        scenario(&a, &b);
        let (sa, sb) = (a.sync.status(), b.sync.status());
        assert_eq!(sa.fingerprint, sb.fingerprint);
        assert_eq!(sa.key_kind, Some("code"));
        assert_eq!(sa.key_store, Some("keychain"));
        assert_eq!(a.sync.code().unwrap().as_str(), code);
        assert_eq!(b.sync.code().unwrap().as_str(), code);
        // A device with another code is another group.
        let c = Device::with_code(&crypto::new_code_secret().unwrap(), &cfg, &drive);
        std::thread::sleep(Duration::from_millis(400));
        assert!(c.view().is_empty());
        assert_ne!(c.sync.status().fingerprint, sa.fingerprint);
    }

    #[test]
    fn legacy_passphrase_devices_keep_syncing() {
        let drive = FakeDrive::default();
        let cfg = drive_cfg();
        let master = crypto::legacy_passphrase_master("correct horse battery").unwrap();
        // One stored as on macOS / Windows (keychain), one as on Linux (DB).
        let a = Device::legacy_in_keychain(&master, &cfg, &drive);
        let b = Device::new(&master, &cfg, &drive);
        scenario(&a, &b);
        let st = a.sync.status();
        assert_eq!(st.key_kind, Some("passphrase"));
        assert_eq!(st.key_store, Some("keychain"));
        assert_eq!(st.fingerprint, b.sync.status().fingerprint);
        assert!(a.sync.code().is_err(), "no code to show for a passphrase");
        // A code with the same bits is not that group.
        assert_ne!(
            Keys::from_master(&crypto::code_master(&master)).group_id,
            Keys::from_master(&master).group_id
        );
    }

    #[test]
    fn switching_from_a_passphrase_to_a_code() {
        let drive = FakeDrive::default();
        let cfg = drive_cfg();
        let master = [41u8; 32];
        let old_group = Keys::from_master(&master).group_id;
        let a = Device::legacy_in_keychain(&master, &cfg, &drive);
        let b = Device::new(&master, &cfg, &drive);
        let c = Device::new(&master, &cfg, &drive);
        a.copy("before the switch");
        wait_until("B and C synced", || {
            b.view().len() == 1 && c.view().len() == 1
        });
        wait_until("A pushed", || a.sync.status().pending == 0);

        // A makes a new code (a new group).
        let secret = crypto::new_code_secret().unwrap();
        let fp = a.sync.set_code(&secret).unwrap();
        a.sync.restart(&cfg);
        let st = a.sync.status();
        assert_eq!(st.key_kind, Some("code"));
        assert_eq!(st.fingerprint.as_deref(), Some(fp.as_str()));
        assert_ne!(st.fingerprint, b.sync.status().fingerprint);
        assert_eq!(
            a.keychain.load(crypto::keystore::MASTER).unwrap(),
            None,
            "legacy key dropped"
        );
        let a_dev = store::device_id(&lock(&a.db)).unwrap();
        wait_until("A's old-group files are cleaned up", || {
            drive
                .files()
                .iter()
                .filter(|(m, _)| m.props["d"] == a_dev)
                .all(|(m, _)| m.props["g"] != old_group)
        });

        // B pastes the new code: its history goes along into the new group.
        b.copy("only B had this");
        wait_until("C (old group) gets B's copy", || c.view().len() == 2);
        b.sync
            .set_code(&crypto::parse_code(&a.sync.code().unwrap()).unwrap())
            .unwrap();
        b.sync.restart(&cfg);
        assert_eq!(b.sync.status().fingerprint.as_deref(), Some(fp.as_str()));
        wait_until("A and B converge in the new group", || {
            a.view().len() == 2 && b.view() == a.view()
        });
        a.copy("after the switch");
        wait_until("B gets it", || b.view().len() == 3);

        // C, still on the passphrase, keeps its old group and sees nothing new.
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(c.view().len(), 2, "{:?}", c.view());
        assert_eq!(c.sync.status().key_kind, Some("passphrase"));
    }

    #[test]
    fn the_sync_secret_never_reaches_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite3");
        let db: Db = Arc::new(Mutex::new(crate::db::open_unencrypted(&path).unwrap()));
        let keychain = Arc::new(MemKeychain::default());
        let drive = FakeDrive::default();
        let sync = SyncHandle::new(db.clone(), Arc::new(|| {}))
            .with_fake_drive(drive.clone(), fast())
            .with_secrets(keychain.clone());
        let secret = crypto::new_code_secret().unwrap();
        sync.set_code(&secret).unwrap();
        let cfg = drive_cfg();
        {
            let conn = lock(&db);
            let mut settings = db::load_settings(&conn).unwrap();
            settings.sync_mode = cfg.mode;
            db::save_settings(&conn, &settings).unwrap();
            save(&conn, "hello", 1).unwrap();
        }
        sync.restart(&cfg);
        wait_until("pushed", || {
            let st = sync.status();
            st.pending == 0 && st.transports[0].last_sync_at.is_some()
        });
        let code = sync.code().unwrap();
        assert_eq!(sync.status().key_store, Some("keychain"));
        assert!(keychain.load(crypto::keystore::CODE).unwrap().is_some());
        sync.stop();
        lock(&db)
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();

        let master = crypto::code_master(&secret);
        let mut bytes = Vec::new();
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            bytes.extend(std::fs::read(entry.unwrap().path()).unwrap());
        }
        assert!(
            bytes.windows(5).any(|w| w == b"hello"),
            "the scan sees the plain DB"
        );
        let needles: Vec<(&str, Vec<u8>)> = vec![
            ("secret", secret.to_vec()),
            ("secret hex", hex::encode(secret).into_bytes()),
            ("secret HEX", hex::encode_upper(secret).into_bytes()),
            ("code", code.as_bytes().to_vec()),
            ("code body", code.replace('-', "").into_bytes()),
            (
                "code data",
                code.replace('-', "").as_bytes()[4..20].to_vec(),
            ),
            ("master", master.to_vec()),
            ("master hex", hex::encode(master).into_bytes()),
        ];
        for (what, needle) in needles {
            assert!(
                !bytes.windows(needle.len()).any(|w| w == needle.as_slice()),
                "{what} found in the database files"
            );
        }
    }

    #[test]
    fn without_a_keychain_the_code_falls_back_to_the_local_db() {
        // Linux development builds only (as the history key's plaintext file).
        let db: Db = Arc::new(Mutex::new(open_in_memory().unwrap()));
        let sync = SyncHandle::new(db.clone(), Arc::new(|| {})).with_secrets(Arc::new(NoKeychain));
        let secret = crypto::new_code_secret().unwrap();
        sync.set_code(&secret).unwrap();
        sync.restart(&SyncConfig::default());
        let st = sync.status();
        assert_eq!(st.key_store, Some("local"));
        assert_eq!(st.key_kind, Some("code"));
        // Restarted app: keys and code come back from the fallback.
        *lock(&sync.keys) = None;
        assert!(sync.load_keys().unwrap().is_some());
        assert_eq!(sync.code().unwrap().as_str(), crypto::format_code(&secret));
    }

    #[test]
    fn not_set_up_reports_a_missing_code() {
        let a = Device::bare(&drive_cfg(), &FakeDrive::default(), fast(), false);
        let st = a.sync.status();
        assert_eq!(st.error.as_deref(), Some("同期コードが未設定です"));
        assert_eq!((st.fingerprint, st.key_kind), (None, None));
        assert!(a.sync.code().is_err());
    }
}
