//! Showing / hiding / positioning the popup panel and the paste flow.

use std::sync::mpsc;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, WebviewWindow};

use crate::platform;
use crate::state::{lock, AppState};

pub const LABEL: &str = "panel";
pub const PANEL_SHOWN: &str = "panel-shown";
/// Time for the target app to regain focus before sending the paste keystroke.
const PASTE_DELAY: Duration = Duration::from_millis(100);

fn window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window(LABEL)
}

/// Shows the panel near the mouse cursor. `view` is "list" or "settings".
pub fn show(app: &AppHandle, view: &str) {
    let Some(win) = window(app) else { return };
    if !win.is_visible().unwrap_or(false) {
        *lock(&app.state::<AppState>().prev_app) = platform::frontmost_app();
        position_near_cursor(app, &win);
    }
    let _ = win.show();
    let _ = win.set_focus();
    let _ = app.emit_to(LABEL, PANEL_SHOWN, view);
}

pub fn hide(app: &AppHandle) {
    if let Some(win) = window(app) {
        let _ = win.hide();
    }
}

pub fn toggle(app: &AppHandle) {
    match window(app) {
        Some(win) if win.is_visible().unwrap_or(false) && win.is_focused().unwrap_or(false) => {
            let _ = win.hide();
        }
        Some(_) => show(app, "list"),
        None => {}
    }
}

fn position_near_cursor(app: &AppHandle, win: &WebviewWindow) {
    let Ok(cursor) = app.cursor_position() else {
        return;
    };
    let Ok(size) = win.outer_size() else { return };
    let monitor = app
        .monitor_from_point(cursor.x, cursor.y)
        .ok()
        .flatten()
        .or_else(|| app.primary_monitor().ok().flatten());

    let (w, h) = (size.width as i32, size.height as i32);
    let (mut x, mut y) = (cursor.x as i32, cursor.y as i32);
    if let Some(m) = monitor {
        let area = m.work_area();
        let (ax, ay) = (area.position.x, area.position.y);
        let (aw, ah) = (area.size.width as i32, area.size.height as i32);
        x = x.clamp(ax, (ax + aw - w).max(ax));
        y = y.clamp(ay, (ay + ah - h).max(ay));
    }
    let _ = win.set_position(PhysicalPosition::new(x, y));
}

/// Runs `f` on the main thread and waits for its result.
fn on_main<T: Send + 'static>(
    app: &AppHandle,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(f());
    })
    .ok()?;
    rx.recv_timeout(Duration::from_secs(3)).ok()
}

/// Hides the panel, re-activates the previous app and (optionally) sends Cmd/Ctrl+V.
/// Blocking: call from a worker thread.
pub fn hide_restore_and_paste(app: &AppHandle, send_keys: bool) -> Result<bool, String> {
    let prev = lock(&app.state::<AppState>().prev_app).take();
    let handle = app.clone();
    on_main(app, move || {
        hide(&handle);
        if let Some(prev) = prev {
            platform::restore_app(prev);
        }
    });
    if !send_keys {
        return Ok(false);
    }
    std::thread::sleep(PASTE_DELAY);
    // Key events go through the main thread: on macOS, keyboard-layout lookups require it.
    on_main(app, send_paste_shortcut).unwrap_or_else(|| Err("timeout".into()))?;
    Ok(true)
}

fn send_paste_shortcut() -> Result<(), String> {
    use enigo::{Direction, Enigo, Key, Keyboard, Settings};

    let settings = Settings {
        open_prompt_to_get_permissions: false,
        ..Settings::default()
    };
    let mut enigo = Enigo::new(&settings).map_err(|e| e.to_string())?;

    #[cfg(target_os = "macos")]
    let (modifier, v) = (Key::Meta, Key::Unicode('v'));
    #[cfg(windows)]
    let (modifier, v) = (Key::Control, Key::V);
    #[cfg(not(any(target_os = "macos", windows)))]
    let (modifier, v) = (Key::Control, Key::Unicode('v'));

    enigo
        .key(modifier, Direction::Press)
        .map_err(|e| e.to_string())?;
    let clicked = enigo.key(v, Direction::Click).map_err(|e| e.to_string());
    enigo
        .key(modifier, Direction::Release)
        .map_err(|e| e.to_string())?;
    clicked
}
