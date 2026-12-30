//! Commands invoked from the frontend (see `src/lib/api.ts`).

use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;

use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_updater::UpdaterExt;

use crate::db::{self, Entry, Payload, Settings};
use crate::formats::Formats;
use crate::pause::{self, Pause};
use crate::platform::Snapshotted;
use crate::restore::{self, Written};
use crate::state::{lock, AppState};
use crate::sync::{self, store as sync_store, SyncStatus};
use crate::update::{self, UpdateInfo};
use crate::watcher::{now_ms, HISTORY_CHANGED};
use crate::{panel, platform, settings};

type CmdResult<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Sync bookkeeping never fails a user action; it only wakes the transports.
fn queued(state: &AppState, r: rusqlite::Result<impl Into<usize>>) {
    match r {
        Ok(n) => {
            if n.into() > 0 {
                state.sync.poke();
            }
        }
        Err(e) => eprintln!("pastetense: sync: {e}"),
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PasteMode {
    /// Enter: with formatting, then the paste keystroke.
    Paste,
    /// Shift+Enter: the text only (no HTML / RTF), then the paste keystroke.
    /// Images and held secrets have no formatting: the same as `Paste`.
    Plain,
    /// ⌘C / Ctrl+C: onto the clipboard (with formatting) without pasting.
    Copy,
}

impl PasteMode {
    /// Whether the paste keystroke is sent afterwards.
    pub fn pastes(self) -> bool {
        self != Self::Copy
    }
}

/// Puts a text entry on the clipboard (abstracted for tests).
pub(crate) trait TextWriter {
    /// The text alone.
    fn text(&mut self, text: &str) -> Result<(), String>;
    /// The text with its HTML / RTF, in one write.
    fn rich(&mut self, text: &str, formats: &Formats) -> Result<(), String>;
}

/// The system clipboard.
pub(crate) struct OsWriter;

impl TextWriter for OsWriter {
    fn text(&mut self, text: &str) -> Result<(), String> {
        platform::exclusive(|| arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text)))
            .map_err(err)
    }

    fn rich(&mut self, text: &str, formats: &Formats) -> Result<(), String> {
        platform::write_rich(text, formats)
    }
}

/// Text plus whatever formatting it was copied with, unless `mode` is
/// `Plain` or there is none (then the text alone, as before 0.1.7).
pub(crate) fn write_text_entry(
    w: &mut impl TextWriter,
    text: &str,
    formats: &Formats,
    mode: PasteMode,
) -> Result<(), String> {
    if mode == PasteMode::Plain || formats.is_empty() {
        w.text(text)
    } else {
        w.rich(text, formats)
    }
}

#[derive(Debug, Serialize)]
pub struct PasteResult {
    pasted: bool,
    message: Option<String>,
}

/// The running app's version (from tauri.conf.json / package.json).
#[tauri::command]
pub fn app_version(app: tauri::AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
pub async fn list_items(
    state: State<'_, AppState>,
    query: String,
    limit: u32,
) -> CmdResult<Vec<Entry>> {
    let mut entries = db::list_entries(&state.db(), &query, limit).map_err(err)?;
    state.held.annotate(&mut entries, now_ms());
    Ok(entries)
}

/// Full text of a text item, for the expanded row (`None` for images / missing rows).
#[tauri::command]
pub async fn get_item_text(state: State<'_, AppState>, id: i64) -> CmdResult<Option<String>> {
    db::content(&state.db(), id).map_err(err)
}

/// Longest URL "ブラウザで開く" hands to the system browser.
const MAX_OPEN_URL: usize = 2048;

/// The item's text as an http(s) URL that is safe to hand to the system
/// browser: one token (no whitespace or control characters), a host, no
/// credentials, at most [`MAX_OPEN_URL`] bytes. Anything else is `None`.
pub(crate) fn safe_http_url(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.len() > MAX_OPEN_URL {
        return None;
    }
    if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let lower = text.get(..8).unwrap_or(text).to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &text[8..]
    } else if lower.starts_with("http://") {
        &text[7..]
    } else {
        return None;
    };
    // The host comes right after "//" (the parser would read "https:///x" as host "x").
    if rest.starts_with(['/', '\\']) {
        return None;
    }
    let url = url::Url::parse(text).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    Some(url.to_string())
}

/// "ブラウザで開く": opens a text item that is an http(s) URL in the system browser.
/// The text is read and checked here; the frontend only names the item.
#[tauri::command]
pub async fn open_item_url(app: AppHandle, state: State<'_, AppState>, id: i64) -> CmdResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let text = db::content(&state.db(), id)
        .map_err(err)?
        .ok_or("項目が見つかりません")?;
    let url = safe_http_url(&text).ok_or("http / https の URL ではありません")?;
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| format!("ブラウザを開けません: {e}"))
}

/// Longest text "貼り付け" in a text field's own menu inserts.
const MAX_FIELD_PASTE: usize = 10_000;

/// The clipboard's text for the edit menu of a text field (the webview cannot
/// read the clipboard without a prompt of its own). The same text Ctrl+V / ⌘V
/// would insert; cut at [`MAX_FIELD_PASTE`] characters.
#[tauri::command]
pub async fn clipboard_text() -> CmdResult<Option<String>> {
    tauri::async_runtime::spawn_blocking(|| {
        let text =
            platform::exclusive(|| arboard::Clipboard::new().and_then(|mut cb| cb.get_text()))
                .ok()
                .map(zeroize::Zeroizing::new)?;
        Some(text.chars().take(MAX_FIELD_PASTE).collect::<String>())
    })
    .await
    .map_err(err)
}

/// A message the UI shows once (see `db::set_notice`).
#[tauri::command]
pub async fn take_notice(state: State<'_, AppState>) -> CmdResult<Option<String>> {
    db::take_notice(&state.db()).map_err(err)
}

#[tauri::command]
pub async fn paste_item(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    mode: PasteMode,
) -> CmdResult<PasteResult> {
    let payload = {
        let conn = state.db();
        let payload = db::payload(&conn, id)
            .map_err(err)?
            .ok_or("項目が見つかりません")?;
        let now = now_ms();
        db::touch(&conn, id, now).map_err(err)?;
        match &payload {
            Payload::Text { text, .. } => queued(&state, sync_store::record_add(&conn, text, now)),
            // Only with image sync on (otherwise images stay local).
            Payload::Image { key } => queued(&state, sync_store::record_add_image(&conn, key, now)),
        }
        payload
    };
    let snapshot = snapshot_for_restore(&state, mode);
    let mut text_hash = None;
    match payload {
        Payload::Text { text, formats } => {
            let hash = db::hash_text(&text);
            text_hash = Some(hash);
            state.mark_self_write(hash);
            write_text_entry(&mut OsWriter, &text, &formats, mode)
                .map_err(|e| format!("クリップボードに書き込めません: {e}"))?;
        }
        Payload::Image { key } => {
            // The full image is only read here; decoding (Windows / Linux) is off the IPC thread.
            let png = state
                .images
                .read_png(&key)
                .map_err(|e| format!("画像を読み込めません: {e}"))?;
            state.mark_image_self_write();
            tauri::async_runtime::spawn_blocking(move || platform::write_image(&png))
                .await
                .map_err(err)?
                .map_err(|e| format!("クリップボードに書き込めません: {e}"))?;
        }
    }
    let _ = app.emit(HISTORY_CHANGED, ());
    let restore = snapshot.map(|s| (s, written(text_hash)));
    finish_paste(app, mode, restore).await
}

/// Paste the secret held for a hole (see `hold`). It is written with the
/// "do not record" markers so other clipboard managers skip it too, and it
/// stays held until its original time runs out.
#[tauri::command]
pub async fn paste_held(
    app: AppHandle,
    state: State<'_, AppState>,
    hole_id: String,
    mode: PasteMode,
) -> CmdResult<PasteResult> {
    let secret = state
        .held
        .secret(&hole_id, now_ms())
        .ok_or("保持期間が終わりました")?;
    let snapshot = snapshot_for_restore(&state, mode);
    state.mark_concealed_self_write();
    platform::write_concealed(&secret)
        .map_err(|e| format!("クリップボードに書き込めません: {e}"))?;
    drop(secret);
    // Never compared by content (no counter means no held secrets anyway).
    let restore = snapshot.map(|s| (s, written(None)));
    finish_paste(app, mode, restore).await
}

/// With "restore the clipboard after pasting" on (and `Paste`), what is on the
/// clipboard now, before the entry is written. A restore still waiting from a
/// paste moments ago is taken over: its snapshot is what the user had.
fn snapshot_for_restore(state: &AppState, mode: PasteMode) -> Option<Snapshotted> {
    if !restore::should_snapshot(state.restore_clipboard.load(Ordering::Relaxed), mode) {
        return None;
    }
    if let Some((snapshot, _)) = state.pending_restore.adopt() {
        return Some(Snapshotted::Taken(snapshot));
    }
    match platform::snapshot(restore::MAX_SNAPSHOT_BYTES) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("pastetense: restore: snapshot failed: {e}");
            None
        }
    }
}

/// Call right after writing the entry.
fn written(text_hash: Option<i64>) -> Written {
    Written {
        count: platform::change_count(),
        text_hash,
    }
}

/// After `RESTORE_DELAY`, writes the snapshot back unless the clipboard changed
/// meanwhile or a newer paste took the snapshot over.
fn schedule_restore(app: AppHandle, snapshot: platform::Snapshot, written: Written) {
    let id = app
        .state::<AppState>()
        .pending_restore
        .park((snapshot, written));
    tauri::async_runtime::spawn_blocking(move || {
        std::thread::sleep(restore::RESTORE_DELAY);
        let state = app.state::<AppState>();
        let Some((snapshot, written)) = state.pending_restore.claim(id) else {
            return;
        };
        let current_text = || {
            arboard::Clipboard::new()
                .and_then(|mut cb| cb.get_text())
                .ok()
                .map(|t| db::hash_text(&zeroize::Zeroizing::new(t)))
        };
        if let Err(skip) = restore::still_ours(written, platform::change_count(), current_text) {
            eprintln!("pastetense: restore: skipped ({skip:?})");
            return;
        }
        state.clear_self_writes();
        // No counter (Linux development): recognised by its text instead.
        #[cfg(not(any(target_os = "macos", windows)))]
        if let Some(text) = platform::snapshot_text(&snapshot) {
            state.mark_self_write(db::hash_text(text));
        }
        if let Some(from) = written.count {
            state.restore_guard.begin(from, std::time::Instant::now());
        }
        let result = platform::restore(&snapshot);
        state.restore_guard.finish(platform::change_count());
        drop(snapshot);
        match result {
            Ok(()) => eprintln!("pastetense: restore: done"),
            Err(e) => eprintln!("pastetense: restore: failed: {e}"),
        }
    });
}

/// Hide the panel, give focus back and (for `Paste`) send the paste keystroke,
/// then schedule the clipboard restore if one was prepared.
async fn finish_paste(
    app: AppHandle,
    mode: PasteMode,
    restore: Option<(Snapshotted, Written)>,
) -> CmdResult<PasteResult> {
    // The keystroke is sent even when the trust check says no: on macOS 27.3+
    // a permission scoped to chosen apps ("System & App Protection Override")
    // may still let it through while AXIsProcessTrusted() reports false. If
    // the OS drops it, the item is still on the clipboard (= copy only).
    let trusted = platform::accessibility_trusted(false);
    let send_keys = mode.pastes();
    let worker_app = app.clone();
    let pasted = tauri::async_runtime::spawn_blocking(move || {
        panel::hide_restore_and_paste(&worker_app, send_keys)
    })
    .await
    .map_err(err)?;
    eprintln!("pastetense: paste: mode={mode:?} trusted={trusted} keystroke={pasted:?}");

    if let Some((snapshot, written)) = restore {
        match restore::plan(snapshot.kind(), matches!(pasted, Ok(true))) {
            Ok(()) => {
                if let Snapshotted::Taken(s) = snapshot {
                    schedule_restore(app, s, written);
                }
            }
            Err(skip) => eprintln!("pastetense: restore: skipped ({skip:?})"),
        }
    }

    let message = match &pasted {
        Err(e) => Some(format!("貼り付けに失敗しました（コピーのみ）: {e}")),
        Ok(_) => None,
    };
    Ok(PasteResult {
        pasted: pasted.unwrap_or(false),
        message,
    })
}

#[tauri::command]
pub async fn toggle_pin(state: State<'_, AppState>, id: i64) -> CmdResult<bool> {
    let conn = state.db();
    let pinned = db::toggle_pin(&conn, id).map_err(err)?;
    queued(&state, sync_store::record_pin(&conn, id, pinned));
    Ok(pinned)
}

#[tauri::command]
pub async fn delete_item(state: State<'_, AppState>, id: i64) -> CmdResult<()> {
    let conn = state.db();
    queued(&state, sync_store::record_delete(&conn, id));
    db::delete(&conn, id).map_err(err)?;
    sweep_images(&state, &conn);
    Ok(())
}

/// Removes the files of image rows that were just deleted.
fn sweep_images(state: &AppState, conn: &rusqlite::Connection) {
    if let Err(e) = state.images.sweep(conn) {
        eprintln!("pastetense: images: {e}");
    }
}

#[tauri::command]
pub async fn clear_unpinned(state: State<'_, AppState>) -> CmdResult<usize> {
    let conn = state.db();
    queued(&state, sync_store::record_clear_unpinned(&conn));
    // Holes are cleared too, so nothing stays plugged.
    state.held.clear();
    let n = db::clear_unpinned(&conn).map_err(err)?;
    sweep_images(&state, &conn);
    Ok(n)
}

/// Apps seen copying since launch, most recent first (memory only), for the
/// "add an excluded app" picker.
#[tauri::command]
pub fn recent_source_apps(state: State<'_, AppState>) -> Vec<crate::apps::App> {
    state.apps.recent()
}

#[tauri::command]
pub async fn sync_status(state: State<'_, AppState>) -> CmdResult<SyncStatus> {
    Ok(state.sync.status())
}

#[derive(Debug, Serialize)]
pub struct NewCode {
    fingerprint: String,
    code: String,
}

/// Start a new sync group: a random 256-bit secret, shown once as a sync
/// code to paste on the other devices. Returns the code and the group's fingerprint.
#[tauri::command]
pub async fn sync_create_code(state: State<'_, AppState>) -> CmdResult<NewCode> {
    let secret = zeroize::Zeroizing::new(sync::crypto::new_code_secret()?);
    let fingerprint = state.sync.set_code(&secret)?;
    restart_sync(&state)?;
    Ok(NewCode {
        fingerprint,
        code: sync::crypto::format_code(&secret),
    })
}

#[derive(Debug, Serialize)]
pub struct Joined {
    fingerprint: String,
    /// "code" or "passphrase": what the input was taken as.
    kind: &'static str,
}

/// Argon2id of a passphrase (about a second): off the async workers.
async fn derive_passphrase(passphrase: String) -> CmdResult<zeroize::Zeroizing<[u8; 32]>> {
    let passphrase = zeroize::Zeroizing::new(passphrase);
    tauri::async_runtime::spawn_blocking(move || {
        sync::crypto::passphrase_master(&passphrase).map(zeroize::Zeroizing::new)
    })
    .await
    .map_err(err)?
}

/// "コードや合言葉を入力": a sync code from another device (recognised by its
/// `PTSC` prefix; a typo fails its checksum) or a passphrase (≥ 10 characters,
/// the same derivation as before 0.1.4, so it joins existing passphrase groups).
#[tauri::command]
pub async fn sync_join(state: State<'_, AppState>, input: String) -> CmdResult<Joined> {
    let input = zeroize::Zeroizing::new(input);
    let joined = if sync::crypto::looks_like_code(&input) {
        let secret = zeroize::Zeroizing::new(sync::crypto::parse_code(&input)?);
        Joined {
            fingerprint: state.sync.set_code(&secret)?,
            kind: "code",
        }
    } else {
        let master = derive_passphrase(input.to_string()).await?;
        Joined {
            fingerprint: state.sync.set_master(&master)?,
            kind: "passphrase",
        }
    };
    restart_sync(&state)?;
    Ok(joined)
}

/// "自分で合言葉を決める": start (or join) the group of a passphrase the user
/// chose. Returns the fingerprint.
#[tauri::command]
pub async fn sync_set_passphrase(
    state: State<'_, AppState>,
    passphrase: String,
) -> CmdResult<String> {
    let master = derive_passphrase(passphrase).await?;
    let fingerprint = state.sync.set_master(&master)?;
    restart_sync(&state)?;
    Ok(fingerprint)
}

/// "他の端末から参加": ask the devices of the same Google account to let this
/// one in. Returns the waiting state (with the check code).
#[tauri::command]
pub async fn sync_pair_start(state: State<'_, AppState>) -> CmdResult<sync::PairJoinStatus> {
    state.sync.pair_start().await
}

#[tauri::command]
pub async fn sync_pair_cancel(state: State<'_, AppState>) -> CmdResult<()> {
    state.sync.pair_cancel().await;
    Ok(())
}

#[tauri::command]
pub fn sync_pair_dismiss(state: State<'_, AppState>) {
    state.sync.pair_dismiss();
}

/// Approve another device's request (never automatic).
#[tauri::command]
pub async fn sync_pair_approve(state: State<'_, AppState>, req_id: String) -> CmdResult<()> {
    state.sync.pair_approve(&req_id).await
}

#[tauri::command]
pub async fn sync_pair_reject(state: State<'_, AppState>, req_id: String) -> CmdResult<()> {
    state.sync.pair_reject(&req_id).await
}

/// Look for requests now (the panel or Settings was opened).
#[tauri::command]
pub fn sync_pair_refresh(state: State<'_, AppState>) {
    state.sync.pair_refresh();
}

/// The sync code of this device's group (shown on request in Settings).
#[tauri::command]
pub async fn sync_reveal_code(state: State<'_, AppState>) -> CmdResult<String> {
    Ok(state.sync.code()?.to_string())
}

/// Put the sync code on the clipboard with the "do not record" markers, the
/// way a held secret is pasted: our own watcher skips it (at most a hole
/// elsewhere), and other clipboard managers skip it too.
#[tauri::command]
pub async fn sync_copy_code(state: State<'_, AppState>) -> CmdResult<()> {
    let code = state.sync.code()?;
    state.mark_concealed_self_write();
    platform::write_concealed(&code).map_err(|e| format!("クリップボードに書き込めません: {e}"))
}

fn restart_sync(state: &AppState) -> CmdResult<()> {
    let settings = db::load_settings(&state.db()).map_err(err)?;
    state
        .sync
        .restart(&sync::SyncConfig::from_settings(&settings));
    Ok(())
}

/// Google sign-in (system browser + loopback redirect). Resolves once signed
/// in, cancelled (`gdrive_cancel_login`) or timed out (5 min).
#[tauri::command]
pub async fn gdrive_login(app: AppHandle, state: State<'_, AppState>) -> CmdResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let client = sync::oauth::client().ok_or("このビルドでは Google Drive を使えません")?;
    let cancel = state.sync.begin_login();
    let flow = sync::oauth::LoginFlow::start(client).await?;
    app.opener()
        .open_url(&flow.auth_url, None::<&str>)
        .map_err(|e| format!("ブラウザを開けません: {e}"))?;
    let code = flow
        .wait(async {
            let _ = cancel.await;
        })
        .await?;
    let http = sync::http::ReqwestHttp::new()?;
    let tokens = sync::oauth::exchange(&http, client, &flow, &code).await?;
    let refresh = tokens.refresh_token.unwrap_or_default();
    state.sync.finish_login(&refresh)?;
    let settings = db::load_settings(&state.db()).map_err(err)?;
    state
        .sync
        .restart(&sync::SyncConfig::from_settings(&settings));
    Ok(())
}

#[tauri::command]
pub fn gdrive_cancel_login(state: State<'_, AppState>) {
    state.sync.cancel_login();
}

/// Forget the Google sign-in and revoke the token (best effort).
#[tauri::command]
pub async fn gdrive_logout(state: State<'_, AppState>) -> CmdResult<()> {
    let token = state.sync.logout_drive()?;
    let settings = db::load_settings(&state.db()).map_err(err)?;
    state
        .sync
        .restart(&sync::SyncConfig::from_settings(&settings));
    if let Some(token) = token {
        let http = sync::http::ReqwestHttp::new()?;
        if let Err(e) = sync::oauth::revoke(&http, &token).await {
            eprintln!("pastetense: revoke: {e}");
        }
    }
    Ok(())
}

/// Delete every pastetense file on Google Drive (all devices and groups),
/// then let this device upload its state again if sync stays on. The history
/// on each device is untouched. Returns how many files were deleted.
#[tauri::command]
pub async fn gdrive_wipe(state: State<'_, AppState>) -> CmdResult<usize> {
    let settings = db::load_settings(&state.db()).map_err(err)?;
    state
        .sync
        .wipe_drive(&sync::SyncConfig::from_settings(&settings))
        .await
}

#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> CmdResult<Settings> {
    let mut s = db::load_settings(&state.db()).map_err(err)?;
    settings::keep_pause(&mut s, state.pause());
    Ok(s)
}

/// Sync command (runs on the main thread): shortcut and autostart APIs prefer it.
#[tauri::command]
pub fn set_settings(app: AppHandle, settings: Settings) -> CmdResult<Settings> {
    settings::apply(&app, settings)
}

/// `minutes`: how long; `None`: until resumed.
#[tauri::command]
pub fn pause_recording(app: AppHandle, minutes: Option<u32>) -> CmdResult<()> {
    pause::set(&app, Pause::starting(minutes, now_ms())?)
}

#[tauri::command]
pub fn resume_recording(app: AppHandle) -> CmdResult<()> {
    pause::set(&app, Pause::Off)
}

/// While the settings screen records a new shortcut, the current global one is
/// unregistered so pressing it reaches the recorder instead of toggling the panel.
#[tauri::command]
pub fn suspend_hotkey(app: AppHandle, state: State<'_, AppState>, suspend: bool) -> CmdResult<()> {
    use tauri_plugin_global_shortcut::GlobalShortcutExt;
    if suspend {
        return app.global_shortcut().unregister_all().map_err(err);
    }
    let hotkey = db::load_settings(&state.db()).map_err(err)?.hotkey;
    settings::register_hotkey(&app, &hotkey, None)
}

#[tauri::command]
pub fn hide_panel(app: AppHandle) {
    panel::hide(&app);
}

#[tauri::command]
pub fn accessibility_trusted(prompt: bool) -> bool {
    platform::accessibility_trusted(prompt)
}

/// System Settings › Privacy & Security. No anchor: the switch lives under
/// "Accessibility" on macOS 26 but "System & App Protection Override" from 27.3,
/// and the old `?Privacy_Accessibility` anchor opens the wrong pane there.
#[cfg(target_os = "macos")]
const PRIVACY_SETTINGS_URL: &str = "x-apple.systempreferences:com.apple.preference.security";

/// Asks for the permission to send synthetic key events. macOS shows its own
/// prompt only once per app identity, so after registering the app in the list
/// (prompt), always open Privacy & Security and hide the panel so it does not cover it.
/// Returns whether access is already granted. Other platforms need nothing.
#[tauri::command]
pub fn request_accessibility(app: AppHandle) -> bool {
    if platform::accessibility_trusted(true) {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        use tauri_plugin_opener::OpenerExt;
        panel::hide(&app);
        if let Err(e) = app.opener().open_url(PRIVACY_SETTINGS_URL, None::<&str>) {
            eprintln!("pastetense: open System Settings: {e}");
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
    false
}

#[tauri::command]
pub async fn check_update(app: AppHandle) -> CmdResult<Option<UpdateInfo>> {
    update::look(&app).await
}

/// What the last check found; no network access.
#[tauri::command]
pub fn available_update(state: State<'_, AppState>) -> Option<UpdateInfo> {
    lock(&state.update).found().cloned()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Records what would have been written.
    #[derive(Default)]
    struct FakeWriter {
        writes: Vec<(String, Option<Formats>)>,
    }

    impl TextWriter for FakeWriter {
        fn text(&mut self, text: &str) -> Result<(), String> {
            self.writes.push((text.into(), None));
            Ok(())
        }
        fn rich(&mut self, text: &str, formats: &Formats) -> Result<(), String> {
            self.writes.push((text.into(), Some(formats.clone())));
            Ok(())
        }
    }

    #[test]
    fn rich_and_plain_writes() {
        let f = Formats::new(Some(b"<b>x</b>".to_vec()), Some(b"{\\rtf1 x}".to_vec()));
        let mut w = FakeWriter::default();
        write_text_entry(&mut w, "x", &f, PasteMode::Paste).unwrap();
        write_text_entry(&mut w, "x", &f, PasteMode::Copy).unwrap();
        write_text_entry(&mut w, "x", &f, PasteMode::Plain).unwrap();
        write_text_entry(&mut w, "y", &Formats::default(), PasteMode::Paste).unwrap();
        assert_eq!(
            w.writes,
            [
                ("x".to_string(), Some(f.clone())),
                ("x".to_string(), Some(f.clone())),
                ("x".to_string(), None),
                ("y".to_string(), None),
            ]
        );
        assert!(PasteMode::Paste.pastes() && PasteMode::Plain.pastes());
        assert!(!PasteMode::Copy.pastes());
        let modes: Vec<PasteMode> = serde_json::from_str(r#"["paste","plain","copy"]"#).unwrap();
        assert_eq!(modes, [PasteMode::Paste, PasteMode::Plain, PasteMode::Copy]);
    }

    #[test]
    fn opens_only_plain_http_urls() {
        assert_eq!(
            safe_http_url("  https://example.com/a?b=c#d \n").as_deref(),
            Some("https://example.com/a?b=c#d")
        );
        assert_eq!(
            safe_http_url("HTTP://Example.com").as_deref(),
            Some("http://example.com/")
        );
        for bad in [
            "",
            "example.com",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://example.com",
            "https://",
            "https:///path",
            "https://\\\\evil.example",
            "https://user:pw@example.com",
            "https://example.com/a b",
            "https://example.com/\u{7}",
            "see https://example.com",
            "https://example.com\nhttps://evil.example",
        ] {
            assert_eq!(safe_http_url(bad), None, "{bad:?}");
        }
        let long = format!("https://example.com/{}", "a".repeat(super::MAX_OPEN_URL));
        assert_eq!(safe_http_url(&long), None);
    }
}
