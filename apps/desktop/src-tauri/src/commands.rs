//! Commands invoked from the frontend (see `src/lib/api.ts`).

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_updater::UpdaterExt;

use crate::db::{self, Item, Settings};
use crate::state::AppState;
use crate::watcher::{now_ms, HISTORY_CHANGED};
use crate::{panel, platform, settings};

type CmdResult<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PasteMode {
    Paste,
    Copy,
}

#[derive(Debug, Serialize)]
pub struct PasteResult {
    pasted: bool,
    message: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UpdateInfo {
    version: String,
    notes: Option<String>,
}

#[tauri::command]
pub async fn list_items(
    state: State<'_, AppState>,
    query: String,
    limit: u32,
) -> CmdResult<Vec<Item>> {
    db::list(&state.db(), &query, limit).map_err(err)
}

#[tauri::command]
pub async fn paste_item(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    mode: PasteMode,
) -> CmdResult<PasteResult> {
    let text = {
        let conn = state.db();
        let text = db::content(&conn, id)
            .map_err(err)?
            .ok_or("項目が見つかりません")?;
        db::touch(&conn, id, now_ms()).map_err(err)?;
        text
    };
    state.mark_self_write(db::hash_text(&text));
    arboard::Clipboard::new()
        .and_then(|mut cb| cb.set_text(text))
        .map_err(|e| format!("クリップボードに書き込めません: {e}"))?;
    let _ = app.emit(HISTORY_CHANGED, ());

    let trusted = platform::accessibility_trusted(false);
    let send_keys = mode == PasteMode::Paste && trusted;
    let worker_app = app.clone();
    let pasted = tauri::async_runtime::spawn_blocking(move || {
        panel::hide_restore_and_paste(&worker_app, send_keys)
    })
    .await
    .map_err(err)?;

    let message = match (&pasted, mode, trusted) {
        (Err(e), _, _) => Some(format!("貼り付けに失敗しました（コピーのみ）: {e}")),
        (Ok(_), PasteMode::Paste, false) => {
            Some("アクセシビリティ権限がないためコピーのみ行いました".into())
        }
        _ => None,
    };
    Ok(PasteResult {
        pasted: pasted.unwrap_or(false),
        message,
    })
}

#[tauri::command]
pub async fn toggle_pin(state: State<'_, AppState>, id: i64) -> CmdResult<bool> {
    db::toggle_pin(&state.db(), id).map_err(err)
}

#[tauri::command]
pub async fn delete_item(state: State<'_, AppState>, id: i64) -> CmdResult<()> {
    db::delete(&state.db(), id).map_err(err)
}

#[tauri::command]
pub async fn clear_unpinned(state: State<'_, AppState>) -> CmdResult<usize> {
    db::clear_unpinned(&state.db()).map_err(err)
}

#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> CmdResult<Settings> {
    db::load_settings(&state.db()).map_err(err)
}

/// Sync command (runs on the main thread): shortcut and autostart APIs prefer it.
#[tauri::command]
pub fn set_settings(app: AppHandle, settings: Settings) -> CmdResult<Settings> {
    settings::apply(&app, settings)
}

#[tauri::command]
pub fn hide_panel(app: AppHandle) {
    panel::hide(&app);
}

#[tauri::command]
pub fn accessibility_trusted(prompt: bool) -> bool {
    platform::accessibility_trusted(prompt)
}

#[tauri::command]
pub async fn check_update(app: AppHandle) -> CmdResult<Option<UpdateInfo>> {
    let update = app.updater().map_err(err)?.check().await.map_err(err)?;
    Ok(update.map(|u| UpdateInfo {
        version: u.version,
        notes: u.body,
    }))
}

#[tauri::command]
pub async fn install_update(app: AppHandle) -> CmdResult<()> {
    let Some(update) = app.updater().map_err(err)?.check().await.map_err(err)? else {
        return Err("アップデートはありません".into());
    };
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(err)?;
    app.restart()
}
