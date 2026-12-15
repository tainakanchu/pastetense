//! Cross-device sync (experimental).
//!
//! Local changes become ops (`op.rs`) stored in an outbox (`store.rs`), are
//! sealed end-to-end (`crypto.rs`) and handed to one or two transports
//! (`folder.rs`, `relay.rs`). Incoming ops are merged deterministically and
//! applied to the history table only (never to the clipboard).

pub mod crypto;
pub mod folder;
pub mod op;
pub mod relay;
pub mod store;
pub mod transport;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tauri::async_runtime::JoinHandle;
use tokio::sync::watch;

use crate::db;
use crate::state::lock;
use crypto::Keys;
use folder::FolderTransport;
use relay::RelayTransport;
use transport::{Incoming, Transport};

pub type Db = Arc<Mutex<Connection>>;
pub type OnChange = Arc<dyn Fn() + Send + Sync>;

/// Approximate op JSON per push (sealed + base64 stays well under 1 MiB).
const PUSH_BATCH_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncMode {
    #[default]
    Off,
    Folder,
    Relay,
    Both,
}

impl SyncMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Folder => "folder",
            Self::Relay => "relay",
            Self::Both => "both",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "folder" => Self::Folder,
            "relay" => Self::Relay,
            "both" => Self::Both,
            _ => Self::Off,
        }
    }

    fn folder(self) -> bool {
        matches!(self, Self::Folder | Self::Both)
    }

    fn relay(self) -> bool {
        matches!(self, Self::Relay | Self::Both)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncConfig {
    pub mode: SyncMode,
    pub folder: String,
    pub relay_url: String,
}

impl SyncConfig {
    pub fn from_settings(s: &db::Settings) -> Self {
        Self {
            mode: s.sync_mode,
            folder: s.sync_folder.clone(),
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
    folder_poll: Duration,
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
            folder_poll: folder::POLL_INTERVAL,
        }
    }

    /// Wake transports after local ops were queued.
    pub fn poke(&self) {
        self.outbox.send_modify(|v| *v = v.wrapping_add(1));
    }

    pub fn status(&self) -> SyncStatus {
        let mut s = lock(&self.status).clone();
        if let Ok(n) = store::outbox_len(&lock(&self.db)) {
            s.pending = n;
        }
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

        let device = {
            let conn = lock(&self.db);
            store::set_emitting(&conn, true).map_err(err)?;
            store::reconcile(&conn).map_err(err)?;
            let device = store::device_id(&conn).map_err(err)?;
            let trimmed = store::trimmed(&conn).map_err(err)?;
            let mut lagging = false;
            for (on, name) in [(cfg.mode.folder(), "folder"), (cfg.mode.relay(), "relay")] {
                lagging |= on && store::pushed(&conn, name).map_err(err)? < trimmed;
            }
            if lagging {
                // A transport missed ops that were already trimmed: re-send state.
                store::queue_snapshot(&conn).map_err(err)?;
            }
            device
        };

        let mut active = Vec::new();
        if cfg.mode.folder() {
            active.push("folder");
        }
        if cfg.mode.relay() {
            active.push("relay");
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

        let mut tasks = lock(&self.tasks);
        let mut errors = Vec::new();
        if cfg.mode.folder() {
            status.transports.push(TransportStatus {
                name: "folder",
                ..Default::default()
            });
            let ckpt = store::checkpoint(&lock(&self.db), "folder").map_err(err)?;
            match FolderTransport::new(
                &PathBuf::from(cfg.folder.trim()),
                &keys.group_id,
                &device,
                ckpt,
            ) {
                Ok(t) => {
                    let t = t.with_interval(self.folder_poll);
                    tasks.push(tauri::async_runtime::spawn(drive(ctx.clone(), t)));
                }
                Err(e) => errors.push(e),
            }
        }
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
                Ok(t) => tasks.push(tauri::async_runtime::spawn(drive(ctx.clone(), t))),
                Err(e) => errors.push(e),
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join(" / "))
        }
    }

    #[cfg(test)]
    fn with_folder_poll(mut self, d: Duration) -> Self {
        self.folder_poll = d;
        self
    }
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

    fn apply_incoming(&self, name: &str, inc: Incoming) -> Result<(), String> {
        let err = |e: rusqlite::Error| e.to_string();
        let mut changed = false;
        let mut bad = 0usize;
        let mut snapshot = false;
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
                snapshot = store::queue_snapshot(&conn).map_err(err)? > 0;
            }
        }
        if snapshot {
            self.outbox.send_modify(|v| *v = v.wrapping_add(1));
        }
        if changed {
            (self.on_change)();
        }
        let received = !inc.envelopes.is_empty();
        self.update(name, |s| {
            if inc.connected || name == "folder" {
                s.connected = true;
            }
            if received {
                s.last_sync_at = Some(store::now_ms());
            }
            s.error = (bad > 0).then(|| format!("{bad} 件を復号できませんでした"));
        });
        Ok(())
    }
}

/// One transport's loop: push pending ops, then wait for local changes or
/// incoming envelopes. Idle cost: a sleeping task (folder: a directory scan
/// every 10 s; relay: one ping frame every 45 s).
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
            }
            inc = t.recv() => match inc {
                Ok(inc) => {
                    if let Err(e) = ctx.apply_incoming(name, inc) {
                        ctx.update(name, |s| s.error = Some(e));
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
    use std::time::Instant;

    use super::*;
    use crate::db::{list, open_in_memory, save, toggle_pin};

    struct Device {
        db: Db,
        sync: SyncHandle,
        changes: Arc<AtomicUsize>,
    }

    impl Device {
        fn new(master: &crypto::Master, cfg: &SyncConfig) -> Self {
            let db: Db = Arc::new(Mutex::new(open_in_memory().unwrap()));
            let changes = Arc::new(AtomicUsize::new(0));
            let c = changes.clone();
            let sync = SyncHandle::new(
                db.clone(),
                Arc::new(move || {
                    c.fetch_add(1, Ordering::SeqCst);
                }),
            )
            .with_folder_poll(Duration::from_millis(100));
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

    #[test]
    fn two_devices_sync_through_a_shared_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = SyncConfig {
            mode: SyncMode::Folder,
            folder: tmp.path().to_string_lossy().into_owned(),
            relay_url: String::new(),
        };
        let master = [3u8; 32];
        let a = Device::new(&master, &cfg);
        let b = Device::new(&master, &cfg);
        scenario(&a, &b);

        // The folder only contains ciphertext.
        let group = Keys::from_master(&master).group_id;
        let dir = tmp.path().join("clipkeep-sync").join(&group);
        let mut logs = 0;
        for e in std::fs::read_dir(&dir).unwrap() {
            let body = std::fs::read_to_string(e.unwrap().path()).unwrap();
            assert!(!body.contains("hello") && !body.contains("日本語"));
            logs += 1;
        }
        assert_eq!(logs, 2);

        // A third device joining later catches up from the logs.
        let c = Device::new(&master, &cfg);
        wait_until("C catches up", || c.view() == a.view());
        let st = c.sync.status();
        assert_eq!(
            st.fingerprint,
            Some(Keys::from_master(&master).fingerprint())
        );
        assert!(st.error.is_none(), "{st:?}");
    }

    #[test]
    fn wrong_passphrase_is_a_different_group() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = SyncConfig {
            mode: SyncMode::Folder,
            folder: tmp.path().to_string_lossy().into_owned(),
            relay_url: String::new(),
        };
        let a = Device::new(&[1u8; 32], &cfg);
        let b = Device::new(&[2u8; 32], &cfg);
        a.copy("secret");
        std::thread::sleep(Duration::from_millis(600));
        assert!(b.view().is_empty());
        assert_ne!(a.sync.status().fingerprint, b.sync.status().fingerprint);
    }

    #[test]
    fn off_mode_records_nothing() {
        let a = Device::new(&[1u8; 32], &SyncConfig::default());
        a.copy("x");
        assert_eq!(a.sync.status().pending, 0);
        assert!(a.sync.status().transports.is_empty());
    }

    /// Needs a running relay, e.g. `pnpm --filter sync-relay dev` and
    /// `CLIPKEEP_RELAY_URL=ws://127.0.0.1:8787 cargo test -- --ignored relay`.
    #[test]
    #[ignore]
    fn two_devices_sync_through_relay() {
        let Ok(url) = std::env::var("CLIPKEEP_RELAY_URL") else {
            panic!("set CLIPKEEP_RELAY_URL");
        };
        let cfg = SyncConfig {
            mode: SyncMode::Relay,
            folder: String::new(),
            relay_url: url,
        };
        // Random room per run.
        let mut master = [0u8; 32];
        getrandom::fill(&mut master).unwrap();
        let a = Device::new(&master, &cfg);
        let b = Device::new(&master, &cfg);
        let t0 = Instant::now();
        scenario(&a, &b);
        eprintln!("relay scenario converged in {:?}", t0.elapsed());
        let st = a.sync.status();
        assert!(st.transports[0].connected, "{st:?}");

        // Late joiner gets the backlog.
        let c = Device::new(&master, &cfg);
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

    /// Folder + relay at once (same ops arrive twice; dedupe by device seq).
    #[test]
    #[ignore]
    fn two_devices_sync_both() {
        let url = std::env::var("CLIPKEEP_RELAY_URL").expect("set CLIPKEEP_RELAY_URL");
        let tmp = tempfile::tempdir().unwrap();
        let cfg = SyncConfig {
            mode: SyncMode::Both,
            folder: tmp.path().to_string_lossy().into_owned(),
            relay_url: url,
        };
        let mut master = [0u8; 32];
        getrandom::fill(&mut master).unwrap();
        let a = Device::new(&master, &cfg);
        let b = Device::new(&master, &cfg);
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
    /// `CLIPKEEP_RELAY_URL=ws://127.0.0.1:8787 cargo test -- --ignored relay_reconnect`.
    #[test]
    #[ignore]
    fn relay_reconnect() {
        let url = std::env::var("CLIPKEEP_RELAY_URL").expect("set CLIPKEEP_RELAY_URL");
        let cfg = SyncConfig {
            mode: SyncMode::Relay,
            folder: String::new(),
            relay_url: url,
        };
        let mut master = [0u8; 32];
        getrandom::fill(&mut master).unwrap();
        let a = Device::new(&master, &cfg);
        let b = Device::new(&master, &cfg);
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
