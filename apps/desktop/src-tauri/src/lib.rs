mod commands;
mod db;
mod hold;
mod panel;
mod placement;
mod platform;
mod settings;
mod state;
mod sync;
mod tray;
mod watcher;

use tauri::{AppHandle, Emitter, Manager, RunEvent, WindowEvent};
use tauri_plugin_global_shortcut::ShortcutState;

use crate::state::AppState;

pub fn run() {
    let builder = tauri::Builder::default()
        // Must be the first plugin: a second launch just opens the panel of the running instance.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            panel::show(app, "list");
        }));
    #[cfg(target_os = "macos")]
    let builder = builder.plugin(tauri_nspanel::init());
    builder
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        panel::toggle(app);
                    }
                })
                .build(),
        )
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let conn = db::open(&dir.join("history.sqlite3"))?;
            let settings = db::load_settings(&conn)?;
            let emitter = app.handle().clone();
            let on_remote_change: sync::OnChange = std::sync::Arc::new(move || {
                let _ = emitter.emit(watcher::HISTORY_CHANGED, ());
            });
            app.manage(AppState::new(conn, &settings, on_remote_change));
            app.state::<AppState>()
                .sync
                .restart(&sync::SyncConfig::from_settings(&settings));

            let handle = app.handle();
            panel::init(handle);
            if let Err(e) = settings::register_hotkey(handle, &settings.hotkey, None) {
                eprintln!("pastetense: {e}");
            }
            tray::create(handle, settings.paused)?;
            watcher::spawn(handle.clone());
            let on_lock = handle.clone();
            platform::watch_lock_and_sleep(std::sync::Arc::new(move || clear_held(&on_lock)));
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != panel::LABEL {
                return;
            }
            match event {
                WindowEvent::Focused(false) => panel::hide(window.app_handle()),
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    panel::hide(window.app_handle());
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_items,
            commands::paste_item,
            commands::paste_held,
            commands::toggle_pin,
            commands::delete_item,
            commands::clear_unpinned,
            commands::get_settings,
            commands::set_settings,
            commands::suspend_hotkey,
            commands::hide_panel,
            commands::accessibility_trusted,
            commands::check_update,
            commands::install_update,
            commands::sync_status,
            commands::sync_set_passphrase,
            commands::gdrive_login,
            commands::gdrive_cancel_login,
            commands::gdrive_logout,
        ])
        .build(tauri::generate_context!())
        .expect("error while building pastetense")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                // Wipe held secrets before the process goes away.
                clear_held(app);
            }
        });
}

/// Screen lock, sleep, quit: forget every held secret.
fn clear_held(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        if state.held.clear() {
            let _ = app.emit(watcher::HISTORY_CHANGED, ());
        }
    }
}
