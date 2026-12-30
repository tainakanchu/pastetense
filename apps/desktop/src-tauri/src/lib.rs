mod apps;
mod atrest;
mod commands;
mod db;
mod formats;
mod hold;
mod images;
mod panel;
mod pause;
mod placement;
mod platform;
mod restore;
mod settings;
mod state;
mod sync;
mod tray;
mod update;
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
            // Encrypted history (see `atrest`): migrates a plaintext one,
            // starts over (keeping the old files) when its key is gone.
            let opened =
                atrest::open_history(&dir, &atrest::OsKeyStore::new(&dir), watcher::now_ms())?;
            if opened.migrated {
                eprintln!("pastetense: history encrypted");
            }
            if opened.ephemeral {
                eprintln!("pastetense: history kept in memory for this run");
            }
            let conn = opened.conn;
            if let Some(notice) = opened.notice {
                db::set_notice(&conn, notice)?;
            }
            let settings = db::load_settings(&conn)?;
            let images =
                images::ImageStore::new(opened.images_dir, images::ImageCipher::new(&opened.key))?;
            drop(opened.key);
            match images.migrate_plaintext() {
                Ok(0) => {}
                Ok(n) => eprintln!("pastetense: encrypted {n} image files"),
                Err(e) => eprintln!("pastetense: images: {e}"),
            }
            if let Err(e) = images.cleanup_orphans(&conn) {
                eprintln!("pastetense: images: {e}");
            }
            let emitter = app.handle().clone();
            let on_remote_change: sync::OnChange = std::sync::Arc::new(move || {
                // Remote ops can delete or prune local image rows: drop their files.
                if let Some(state) = emitter.try_state::<AppState>() {
                    if let Err(e) = state.images.sweep(&state.db()) {
                        eprintln!("pastetense: images: {e}");
                    }
                }
                let _ = emitter.emit(watcher::HISTORY_CHANGED, ());
            });
            app.manage(AppState::new(conn, images, &settings, on_remote_change));
            let pair_emitter = app.handle().clone();
            app.state::<AppState>()
                .sync
                .set_on_pair(std::sync::Arc::new(move || {
                    // Device linking changed: the panel / Settings refetch, the tray shows the count.
                    let _ = pair_emitter.emit(sync::PAIR_CHANGED, ());
                    tray::set_pair_requests(&pair_emitter);
                }));
            app.state::<AppState>()
                .sync
                .restart(&sync::SyncConfig::from_settings(&settings));

            let handle = app.handle();
            panel::init(handle);
            if let Err(e) = settings::register_hotkey(handle, &settings.hotkey, None) {
                eprintln!("pastetense: {e}");
            }
            tray::create(handle, handle.state::<AppState>().pause())?;
            watcher::spawn(handle.clone());
            update::spawn(handle);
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
        // Thumbnails for the list: only `<key>.thumb.png`, decrypted in memory
        // (see `ImageStore::serve_thumb`); full images are never served.
        .register_asynchronous_uri_scheme_protocol(images::SCHEME, |ctx, request, responder| {
            let path = request.uri().path().to_string();
            let app = ctx.app_handle().clone();
            std::thread::spawn(move || {
                let body = app
                    .try_state::<AppState>()
                    .and_then(|state| state.images.serve_thumb(&path));
                responder.respond(thumb_response(body));
            });
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_version,
            commands::list_items,
            commands::get_item_text,
            commands::open_item_url,
            commands::clipboard_text,
            commands::take_notice,
            commands::paste_item,
            commands::paste_held,
            commands::toggle_pin,
            commands::delete_item,
            commands::clear_unpinned,
            commands::get_settings,
            commands::set_settings,
            commands::pause_recording,
            commands::resume_recording,
            commands::suspend_hotkey,
            commands::hide_panel,
            commands::accessibility_trusted,
            commands::request_accessibility,
            commands::check_update,
            commands::available_update,
            commands::install_update,
            commands::recent_source_apps,
            commands::sync_status,
            commands::sync_create_code,
            commands::sync_join,
            commands::sync_set_passphrase,
            commands::sync_pair_start,
            commands::sync_pair_cancel,
            commands::sync_pair_dismiss,
            commands::sync_pair_approve,
            commands::sync_pair_reject,
            commands::sync_pair_refresh,
            commands::sync_reveal_code,
            commands::sync_copy_code,
            commands::gdrive_login,
            commands::gdrive_cancel_login,
            commands::gdrive_logout,
            commands::gdrive_wipe,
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

fn thumb_response(body: Option<Vec<u8>>) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::{header, Response, StatusCode};
    let builder = Response::builder().header(header::CACHE_CONTROL, "max-age=31536000, immutable");
    let res = match body {
        Some(bytes) => builder
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/png")
            .body(bytes),
        None => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Vec::new()),
    };
    res.unwrap_or_default()
}

/// Screen lock, sleep, quit: forget every held secret.
fn clear_held(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        if state.held.clear() {
            let _ = app.emit(watcher::HISTORY_CHANGED, ());
        }
    }
}
