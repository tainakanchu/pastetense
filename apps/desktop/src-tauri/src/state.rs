use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tauri::menu::MenuItem;
use tauri::Wry;

use crate::db::Settings;
use crate::sync::{OnChange, SyncHandle};

/// How long a self-written clipboard value is ignored by the watcher.
const SELF_WRITE_WINDOW: Duration = Duration::from_secs(3);

pub struct AppState {
    db: Arc<Mutex<Connection>>,
    pub paused: AtomicBool,
    pub max_items: AtomicU32,
    /// Hash + time of the last text this app wrote to the clipboard.
    self_write: Mutex<Option<(i64, Instant)>>,
    /// App that had focus before the panel was shown (pid on macOS, HWND on Windows).
    pub prev_app: Mutex<Option<i64>>,
    pub pause_menu_item: Mutex<Option<MenuItem<Wry>>>,
    pub sync: SyncHandle,
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AppState {
    pub fn new(conn: Connection, settings: &Settings, on_remote_change: OnChange) -> Self {
        let db = Arc::new(Mutex::new(conn));
        Self {
            sync: SyncHandle::new(db.clone(), on_remote_change),
            db,
            paused: AtomicBool::new(settings.paused),
            max_items: AtomicU32::new(settings.max_items),
            self_write: Mutex::new(None),
            prev_app: Mutex::new(None),
            pause_menu_item: Mutex::new(None),
        }
    }

    pub fn db(&self) -> MutexGuard<'_, Connection> {
        lock(&self.db)
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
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
