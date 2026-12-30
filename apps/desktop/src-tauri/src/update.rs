//! Looking for a newer version: on request, and about once a day while the app
//! runs. Nothing here downloads or installs (that is `commands::install_update`).

use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;

use crate::state::{lock, AppState};
use crate::tray;
use crate::watcher::now_ms;

/// Event: the remembered version changed (also to none).
pub const UPDATE_CHANGED: &str = "update-changed";

const TIMEOUT: Duration = Duration::from_secs(30);
const FIRST_LOOK: Duration = Duration::from_secs(60);
/// How often to ask `due`: a day-long timer might not advance during sleep.
const TICK: Duration = Duration::from_secs(60 * 60);
const EVERY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: Option<String>,
}

/// What the last successful check said (memory only).
#[derive(Default)]
pub struct Remembered {
    found: Option<UpdateInfo>,
    checked_at: Option<i64>,
}

impl Remembered {
    pub fn found(&self) -> Option<&UpdateInfo> {
        self.found.as_ref()
    }

    /// True when the version differs from the one remembered before.
    fn record(&mut self, found: Option<UpdateInfo>, now: i64) -> bool {
        let version = |u: &Option<UpdateInfo>| u.as_ref().map(|u| u.version.clone());
        let changed = version(&self.found) != version(&found);
        self.found = found;
        self.checked_at = Some(now);
        changed
    }
}

/// Asks the updater and remembers the answer. A failure changes nothing.
pub async fn look(app: &AppHandle) -> Result<Option<UpdateInfo>, String> {
    let updater = app
        .updater_builder()
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;
    let found = updater
        .check()
        .await
        .map_err(|e| e.to_string())?
        .map(|u| UpdateInfo {
            version: u.version,
            notes: u.body,
        });
    let changed = lock(&app.state::<AppState>().update).record(found.clone(), now_ms());
    tray::set_update(app);
    if changed {
        let _ = app.emit(UPDATE_CHANGED, ());
    }
    Ok(found)
}

/// The background check. Not in debug builds: development stays off GitHub.
pub fn spawn(app: &AppHandle) {
    if cfg!(debug_assertions) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_LOOK).await;
        loop {
            let (enabled, last_ok) = {
                let state = app.state::<AppState>();
                let last_ok = lock(&state.update).checked_at;
                (state.check_updates.load(Ordering::Relaxed), last_ok)
            };
            if due(enabled, last_ok, now_ms()) {
                if let Err(e) = look(&app).await {
                    eprintln!("pastetense: update: {e}");
                }
            }
            tokio::time::sleep(TICK).await;
        }
    });
}

/// Wall-clock based. `last_ok` is the last successful check since the start.
fn due(enabled: bool, last_ok: Option<i64>, now_ms: i64) -> bool {
    enabled && last_ok.is_none_or(|last| now_ms < last || now_ms - last >= EVERY_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_once_a_day() {
        let t = 1_700_000_000_000;
        assert!(due(true, None, t));
        assert!(!due(true, Some(t), t));
        assert!(!due(true, Some(t), t + EVERY_MS - 1));
        assert!(due(true, Some(t), t + EVERY_MS));
        // The clock went back.
        assert!(due(true, Some(t), t - 1));
        assert!(!due(false, None, t));
        assert!(!due(false, Some(t), t + EVERY_MS));
    }

    #[test]
    fn changes_are_by_version() {
        let info = |v: &str, notes: Option<&str>| {
            Some(UpdateInfo {
                version: v.into(),
                notes: notes.map(Into::into),
            })
        };
        let mut r = Remembered::default();
        assert!(!r.record(None, 1));
        assert_eq!(r.checked_at, Some(1));
        assert!(r.record(info("0.1.9", None), 2));
        assert!(!r.record(info("0.1.9", Some("notes")), 3));
        assert_eq!(r.found().unwrap().notes.as_deref(), Some("notes"));
        assert!(r.record(info("0.2.0", None), 4));
        assert!(r.record(None, 5));
        assert_eq!((r.found(), r.checked_at), (None, Some(5)));
    }
}
