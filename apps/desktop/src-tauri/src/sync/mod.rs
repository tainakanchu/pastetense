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

use crate::db;
use crate::state::lock;
use crypto::Keys;
use gdrive::{DriveApi, DriveAuth, GDriveTransport, GoogleDrive};
use relay::RelayTransport;
use tokio::sync::oneshot;
use transport::{Incoming, Transport};

pub type Db = Arc<Mutex<Connection>>;
pub type OnChange = Arc<dyn Fn() + Send + Sync>;

/// Approximate op JSON per push (sealed + base64 stays well under 1 MiB).
const PUSH_BATCH_BYTES: usize = 512 * 1024;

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
}

impl SyncConfig {
    pub fn from_settings(s: &db::Settings) -> Self {
        Self {
            mode: s.sync_mode,
            relay_url: s.sync_relay_url.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransportStatus {
    pub name: &'static str,
    pub connected: bool,
    pub last_sync_at: Option<i64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    pub mode: SyncMode,
    /// Short code derived from the group; equal on devices that will sync.
    pub fingerprint: Option<String>,
    /// Where the key is stored: "keychain" or "local" (plaintext in the DB).
    pub key_store: Option<&'static str>,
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
            #[cfg(test)]
            fake_drive: None,
        }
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

    fn load_keys(&self) -> Result<Option<(Keys, &'static str)>, String> {
        if let Some(k) = lock(&self.keys).clone() {
            return Ok(Some(k));
        }
        let loaded = match crypto::keystore::load()? {
            Some(master) => Some((Keys::from_master(&master), "keychain")),
            None => {
                let conn = lock(&self.db);
                match store::meta(&conn, "master").map_err(|e| e.to_string())? {
                    Some(hex) => Some((Keys::from_master(&crypto::parse_master(&hex)?), "local")),
                    None => None,
                }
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

    /// Store a new master key (from `crypto::derive_master`). Switching to a
    /// different group resets the merge state for the new group.
    pub fn set_master(&self, master: &crypto::Master) -> Result<String, String> {
        // Running transports belong to the previous group.
        self.stop();
        let keys = Keys::from_master(master);
        let in_keychain = crypto::keystore::save(master)?;
        {
            let conn = lock(&self.db);
            let res = if in_keychain {
                store::del_meta(&conn, "master")
            } else {
                // TODO: plaintext fallback (platforms without a supported OS keychain;
                // only Linux dev builds). The history DB itself is not encrypted either.
                store::set_meta(&conn, "master", &hex::encode(master))
            };
            let kind = if in_keychain { "keychain" } else { "local" };
            res.and_then(|_| store::set_group(&conn, &keys.group_id))
                .and_then(|_| store::set_meta(&conn, "fingerprint", &keys.fingerprint()))
                .and_then(|_| store::set_meta(&conn, "key_store", kind))
                .map_err(|e| e.to_string())?;
        }
        let fp = keys.fingerprint();
        *lock(&self.keys) = Some((keys, if in_keychain { "keychain" } else { "local" }));
        Ok(fp)
    }

    fn stop(&self) {
        for t in lock(&self.tasks).drain(..) {
            t.abort();
        }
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
        }
        if cfg.mode == SyncMode::Off {
            store::set_emitting(&lock(&self.db), false).map_err(err)?;
            return Ok(());
        }
        let Some((keys, _)) = self.load_keys()? else {
            store::set_emitting(&lock(&self.db), false).map_err(err)?;
            return Err("同期パスフレーズが未設定です".into());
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

/// One transport's loop: push pending ops, then wait for local changes or
/// incoming envelopes. Idle cost: a sleeping task (Drive: one changes request
/// every 8 s, every 60 s when idle; relay: one ping frame every 45 s).
async fn drive<T: Transport>(ctx: Arc<Ctx>, mut t: T) {
    let name = t.name();
    let mut outbox = ctx.outbox.subscribe();
    loop {
        if let Err(e) = ctx.push_pending(&mut t).await {
            // "Not connected" is expected while reconnecting; keep the real cause visible.
            if e != relay::NOT_CONNECTED {
                ctx.update(name, |s| s.error = Some(e));
            }
        }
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
    use gdrive::fake::FakeDrive;

    struct Device {
        db: Db,
        sync: SyncHandle,
        changes: Arc<AtomicUsize>,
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
            let db: Db = Arc::new(Mutex::new(open_in_memory().unwrap()));
            let changes = Arc::new(AtomicUsize::new(0));
            let c = changes.clone();
            let sync = SyncHandle::new(
                db.clone(),
                Arc::new(move || {
                    c.fetch_add(1, Ordering::SeqCst);
                }),
            )
            .with_fake_drive(drive.clone(), opts);
            // Bypass the OS keychain in tests: store as the Linux fallback does.
            {
                let conn = lock(&db);
                let keys = Keys::from_master(master);
                store::set_meta(&conn, "master", &hex::encode(master)).unwrap();
                store::set_group(&conn, &keys.group_id).unwrap();
                store::set_meta(&conn, "fingerprint", &keys.fingerprint()).unwrap();
            }
            sync.restart(cfg);
            Self { db, sync, changes }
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
    fn wrong_passphrase_is_a_different_group() {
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
}
