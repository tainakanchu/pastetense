//! Background thread polling a cheap clipboard change counter.

use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter, Manager};

use crate::db::{self, Saved};
use crate::platform;
use crate::state::AppState;
use crate::sync;

const POLL_INTERVAL: Duration = Duration::from_millis(400);
pub const HISTORY_CHANGED: &str = "history-changed";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn spawn(app: AppHandle) {
    let result = thread::Builder::new()
        .name("clipboard-watcher".into())
        .spawn(move || run(app));
    if let Err(e) = result {
        eprintln!("clipkeep: failed to start clipboard watcher: {e}");
    }
}

fn run(app: AppHandle) {
    let mut clipboard: Option<arboard::Clipboard> = None;
    let mut last_count = platform::change_count();
    // Only used when no change counter exists (Linux dev fallback).
    let mut last_hash: Option<i64> = None;

    loop {
        thread::sleep(POLL_INTERVAL);
        let state = app.state::<AppState>();

        let count = platform::change_count();
        let has_counter = count.is_some();
        if has_counter {
            if count == last_count {
                continue;
            }
            last_count = count;
        }
        // While paused we still follow the counter so resuming doesn't capture stale content.
        if state.is_paused() || platform::is_sensitive() {
            continue;
        }

        if clipboard.is_none() {
            clipboard = arboard::Clipboard::new().ok();
        }
        let Some(cb) = clipboard.as_mut() else {
            continue;
        };
        // Non-text content (images, files) simply yields an error here.
        let Ok(text) = cb.get_text() else {
            continue;
        };

        let hash = db::hash_text(&text);
        if !has_counter {
            if last_hash == Some(hash) {
                continue;
            }
            last_hash = Some(hash);
        }
        if text.trim().is_empty() || text.len() > db::MAX_TEXT_BYTES {
            continue;
        }
        if state.take_self_write(hash) {
            continue;
        }

        let mut queued = false;
        let result = {
            let conn = state.db();
            let now = now_ms();
            db::save(&conn, &text, now).and_then(|saved| {
                // Sync bookkeeping must never block capturing.
                match sync::store::record_add(&conn, &text, now) {
                    Ok(q) => queued = q,
                    Err(e) => eprintln!("clipkeep: sync: {e}"),
                }
                if matches!(saved, Saved::Inserted(_)) {
                    // Pruning is local-only: it never emits Delete ops.
                    db::prune(
                        &conn,
                        state.max_items.load(std::sync::atomic::Ordering::Relaxed),
                    )?;
                }
                Ok(())
            })
        };
        if queued {
            state.sync.poke();
        }
        drop(text);
        match result {
            Ok(()) => {
                let _ = app.emit(HISTORY_CHANGED, ());
            }
            Err(e) => eprintln!("clipkeep: failed to store clipboard item: {e}"),
        }
    }
}
