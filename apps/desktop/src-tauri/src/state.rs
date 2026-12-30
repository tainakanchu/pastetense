use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::Connection;

use crate::apps::AppFilter;
use crate::db::Settings;
use crate::hold::{self, SecretHold};
use crate::images::ImageStore;
use crate::pause::Pause;
use crate::platform::Snapshot;
use crate::restore::{Pending, RestoreGuard, Written};
use crate::sync::{OnChange, SyncHandle};
use crate::tray::TrayMenu;
use crate::update::Remembered;

/// How long a self-written clipboard value is ignored by the watcher.
const SELF_WRITE_WINDOW: Duration = Duration::from_secs(3);
/// After we write a held secret (with "do not record" markers, so it cannot be
/// matched by content) any marked change in this window is our own.
const CONCEALED_SELF_WRITE_WINDOW: Duration = Duration::from_millis(1500);

pub struct AppState {
    db: Arc<Mutex<Connection>>,
    /// Changed through `pause::set` only.
    pub pause: Mutex<Pause>,
    pub max_items: AtomicU32,
    /// Hash + time of the last text this app wrote to the clipboard.
    self_write: Mutex<Option<(i64, Instant)>>,
    /// App that had focus before the panel was shown (pid on macOS, HWND on Windows).
    pub prev_app: Mutex<Option<i64>>,
    /// Tray menu and its optional items (only locked on the main thread).
    pub tray_menu: Mutex<Option<TrayMenu>>,
    pub check_updates: AtomicBool,
    /// The newer version found, if any.
    pub update: Mutex<Remembered>,
    pub sync: SyncHandle,
    /// Concealed copies held in memory only (see `hold`).
    pub held: SecretHold,
    pub secret_hold: AtomicBool,
    pub secret_hold_secs: AtomicU32,
    concealed_self_write: Mutex<Option<Instant>>,
    pub record_images: AtomicBool,
    /// Shared with sync (downloaded images are written here).
    pub images: Arc<ImageStore>,
    /// When we last wrote an image to the clipboard (its re-read pixels may
    /// differ, e.g. colour space, so it is matched by time, not content).
    image_self_write: Mutex<Option<Instant>>,
    /// Put the previous clipboard back after pasting (see `restore`).
    pub restore_clipboard: AtomicBool,
    /// The restore waiting for its delay (snapshot in memory only).
    pub pending_restore: Pending<(Snapshot, Written)>,
    /// Lets the watcher skip the restore write.
    pub restore_guard: RestoreGuard,
    /// Excluded apps, and the apps seen copying this session (memory only).
    pub apps: AppFilter,
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AppState {
    pub fn new(
        conn: Connection,
        images: ImageStore,
        settings: &Settings,
        on_remote_change: OnChange,
    ) -> Self {
        let db = Arc::new(Mutex::new(conn));
        let images = Arc::new(images);
        Self {
            sync: SyncHandle::new(db.clone(), on_remote_change).with_images(images.clone()),
            db,
            pause: Mutex::new(Pause::from_stored(settings.paused, settings.paused_until)),
            max_items: AtomicU32::new(settings.max_items),
            self_write: Mutex::new(None),
            prev_app: Mutex::new(None),
            tray_menu: Mutex::new(None),
            check_updates: AtomicBool::new(settings.check_updates),
            update: Mutex::default(),
            held: SecretHold::default(),
            secret_hold: AtomicBool::new(settings.secret_hold),
            secret_hold_secs: AtomicU32::new(hold::clamp_secs(settings.secret_hold_secs)),
            concealed_self_write: Mutex::new(None),
            record_images: AtomicBool::new(settings.record_images),
            images,
            image_self_write: Mutex::new(None),
            restore_clipboard: AtomicBool::new(settings.restore_clipboard),
            pending_restore: Pending::default(),
            restore_guard: RestoreGuard::default(),
            apps: AppFilter::new(settings.excluded_apps.clone()),
        }
    }

    pub fn db(&self) -> MutexGuard<'_, Connection> {
        lock(&self.db)
    }

    /// The lock itself, for work that takes and releases it more than once.
    pub fn db_mutex(&self) -> &Mutex<Connection> {
        &self.db
    }

    pub fn mark_image_self_write(&self) {
        *lock(&self.image_self_write) = Some(Instant::now());
    }

    /// True (and clears the mark) for the first image change after our own write.
    pub fn take_image_self_write(&self) -> bool {
        lock(&self.image_self_write)
            .take()
            .is_some_and(|at| at.elapsed() < SELF_WRITE_WINDOW)
    }

    /// After a restore our pasted entry is gone from the clipboard: an unused
    /// self-write mark would otherwise swallow the user's next copy.
    pub fn clear_self_writes(&self) {
        *lock(&self.self_write) = None;
        *lock(&self.image_self_write) = None;
    }

    /// Any of our own clipboard writes is recent (not consumed yet).
    pub fn has_recent_self_write(&self) -> bool {
        let recent =
            |at: Option<Instant>, window: Duration| at.is_some_and(|t| t.elapsed() < window);
        recent(lock(&self.self_write).map(|(_, at)| at), SELF_WRITE_WINDOW)
            || recent(*lock(&self.image_self_write), SELF_WRITE_WINDOW)
            || recent(
                *lock(&self.concealed_self_write),
                CONCEALED_SELF_WRITE_WINDOW,
            )
    }

    pub fn pause(&self) -> Pause {
        *lock(&self.pause)
    }

    pub fn is_paused(&self) -> bool {
        self.pause() != Pause::Off
    }

    /// Hold time in ms while secret hold is on, else `None`.
    pub fn hold_ttl_ms(&self) -> Option<i64> {
        self.secret_hold
            .load(Ordering::Relaxed)
            .then(|| i64::from(self.secret_hold_secs.load(Ordering::Relaxed)) * 1000)
    }

    pub fn mark_concealed_self_write(&self) {
        *lock(&self.concealed_self_write) = Some(Instant::now());
    }

    /// True while a marked clipboard change is most likely our own paste of a held secret.
    pub fn is_concealed_self_write(&self) -> bool {
        lock(&self.concealed_self_write)
            .is_some_and(|at| at.elapsed() < CONCEALED_SELF_WRITE_WINDOW)
    }

    pub fn mark_self_write(&self, hash: i64) {
        *lock(&self.self_write) = Some((hash, Instant::now()));
    }

    /// True (and clears the mark) if `hash` is the text we just wrote ourselves.
    pub fn take_self_write(&self, hash: i64) -> bool {
        let mut guard = lock(&self.self_write);
        match *guard {
            Some((h, at)) if h == hash && at.elapsed() < SELF_WRITE_WINDOW => {
                *guard = None;
                true
            }
            _ => false,
        }
    }
}
