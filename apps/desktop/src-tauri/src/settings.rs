//! Applying settings: persist, re-register the hotkey, autostart, prune.

use std::sync::atomic::Ordering;

use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_global_shortcut::GlobalShortcutExt;

use crate::apps;
use crate::db::{self, Settings};
use crate::hold::{self, SecretHold};
use crate::pause::Pause;
use crate::state::AppState;
use crate::sync::SyncConfig;
use crate::watcher::HISTORY_CHANGED;

pub const MIN_ITEMS: u32 = 10;
pub const MAX_ITEMS: u32 = 100_000;

/// Replaces the registered global shortcut. On failure the previous one is restored.
pub fn register_hotkey(
    app: &AppHandle,
    hotkey: &str,
    previous: Option<&str>,
) -> Result<(), String> {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();
    if let Err(e) = gs.register(hotkey) {
        if let Some(prev) = previous {
            let _ = gs.register(prev);
        }
        return Err(format!("ショートカット「{hotkey}」を登録できません: {e}"));
    }
    Ok(())
}

/// Pausing is not a setting to save (see `pause`): the settings screen sends the
/// whole object, which may predate a pause made in the tray.
pub fn keep_pause(settings: &mut Settings, current: Pause) {
    (settings.paused, settings.paused_until) = current.stored();
}

pub fn apply(app: &AppHandle, mut next: Settings) -> Result<Settings, String> {
    let state = app.state::<AppState>();
    let prev = db::load_settings(&state.db()).map_err(|e| e.to_string())?;

    next.hotkey = next.hotkey.trim().to_string();
    next.sync_relay_url = next.sync_relay_url.trim().to_string();
    next.max_items = next.max_items.clamp(MIN_ITEMS, MAX_ITEMS);
    next.secret_hold_secs = hold::clamp_secs(next.secret_hold_secs);
    next.excluded_apps =
        apps::normalize(std::mem::take(&mut next.excluded_apps), apps::WINDOWS_RULES);

    if next.hotkey != prev.hotkey {
        if next.hotkey.is_empty() {
            return Err("ショートカットが空です".into());
        }
        register_hotkey(app, &next.hotkey, Some(&prev.hotkey))?;
    }

    if next.launch_at_login != prev.launch_at_login {
        let autostart = app.autolaunch();
        let res = if next.launch_at_login {
            autostart.enable()
        } else {
            autostart.disable()
        };
        if let Err(e) = res {
            // Keep the previous hotkey/other changes consistent: roll back only this flag.
            next.launch_at_login = prev.launch_at_login;
            eprintln!("pastetense: autostart change failed: {e}");
        }
    }

    keep_pause(&mut next, state.pause());
    state.max_items.store(next.max_items, Ordering::Relaxed);

    state.secret_hold.store(next.secret_hold, Ordering::Relaxed);
    state
        .secret_hold_secs
        .store(next.secret_hold_secs, Ordering::Relaxed);
    apply_hold(&state.held, &prev, &next);
    state
        .record_images
        .store(next.record_images, Ordering::Relaxed);
    state
        .restore_clipboard
        .store(next.restore_clipboard, Ordering::Relaxed);
    state
        .check_updates
        .store(next.check_updates, Ordering::Relaxed);
    state.apps.set_excluded(next.excluded_apps.clone());

    {
        let conn = state.db();
        db::save_settings(&conn, &next).map_err(|e| e.to_string())?;
        if next.max_items < prev.max_items {
            db::prune(&conn, next.max_items).map_err(|e| e.to_string())?;
            if let Err(e) = state.images.sweep(&conn) {
                eprintln!("pastetense: images: {e}");
            }
        }
    }
    let sync_cfg = SyncConfig::from_settings(&next);
    if sync_cfg != SyncConfig::from_settings(&prev) {
        state.sync.restart(&sync_cfg);
    }
    let _ = app.emit(HISTORY_CHANGED, ());
    Ok(next)
}

/// Turning secret hold off drops everything held; a shorter time applies at once.
fn apply_hold(held: &SecretHold, prev: &Settings, next: &Settings) {
    if !next.secret_hold {
        held.clear();
    } else if next.secret_hold_secs < prev.secret_hold_secs {
        held.shorten(i64::from(next.secret_hold_secs) * 1000);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeroize::Zeroizing;

    #[test]
    fn turning_secret_hold_off_clears_everything() {
        let held = SecretHold::default();
        let on = Settings {
            secret_hold: true,
            ..Settings::default()
        };
        held.hold("a", Zeroizing::new("pw".into()), 0, 120_000);
        held.hold("b", Zeroizing::new("pw2".into()), 0, 120_000);
        // Unrelated change: kept.
        apply_hold(&held, &on, &on);
        assert!(held.secret("a", 1).is_some());
        // Shorter time: applies to what is already held.
        let short = Settings {
            secret_hold_secs: 30,
            ..on.clone()
        };
        apply_hold(&held, &on, &short);
        assert_eq!(held.held_until("a", 1), Some(30_000));
        // Off: everything goes.
        let off = Settings {
            secret_hold: false,
            ..on.clone()
        };
        apply_hold(&held, &short, &off);
        assert!(held.is_empty());
    }

    #[test]
    fn saving_settings_keeps_the_current_pause() {
        // What the settings screen sends may predate a pause or a resume.
        let stale = Settings {
            paused: true,
            paused_until: Some(5),
            max_items: 50,
            ..Settings::default()
        };
        for (current, paused, until) in [
            (Pause::Off, false, None),
            (Pause::Until(2000), true, Some(2000)),
            (Pause::UntilResumed, true, None),
        ] {
            let mut next = stale.clone();
            keep_pause(&mut next, current);
            assert_eq!((next.paused, next.paused_until), (paused, until));
            assert_eq!(next.max_items, 50);
        }
    }
}
