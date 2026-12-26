//! Showing / hiding / positioning the popup panel and the paste flow.
//!
//! On macOS the panel window is converted to a non-activating `NSPanel`
//! (see [`macos`]): it floats over fullscreen apps, takes keyboard focus without
//! activating pastetense, and so the app the user was typing into stays active.
//! If that conversion fails at runtime, the regular window path is used
//! (activate pastetense on show, re-activate the previous app before pasting).

use std::sync::mpsc;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

use crate::platform;
use crate::state::{lock, AppState};

pub const LABEL: &str = "panel";
pub const PANEL_SHOWN: &str = "panel-shown";
pub const PANEL_HIDDEN: &str = "panel-hidden";
/// Fallback path: time for the re-activated app to take focus before Cmd/Ctrl+V.
#[cfg_attr(windows, allow(dead_code))]
const RESTORE_DELAY: Duration = Duration::from_millis(100);
/// Non-activating panel: the target app never lost activation; only give the
/// window server a moment to hand key status back after the panel orders out.
#[cfg(target_os = "macos")]
const PANEL_PASTE_DELAY: Duration = Duration::from_millis(40);
/// Windows: how long to wait for the remembered window to be foreground again.
#[cfg(windows)]
const FOREGROUND_TIMEOUT: Duration = Duration::from_millis(300);

fn window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window(LABEL)
}

/// One-time window setup, called from `setup` (main thread).
pub fn init(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    if let Some(win) = window(app) {
        macos::convert(&win);
    }
    #[cfg(windows)]
    if let Some(win) = window(app) {
        webview2::no_browser_ui(&win);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = app;
}

#[cfg(windows)]
mod webview2 {
    //! The panel is an app, not a browser page: WebView2's own context menu
    //! (戻る / 最新の情報に更新 / 名前を付けて保存 / 印刷…) and its browser
    //! accelerator keys (F5, Ctrl+R, Ctrl+P, Ctrl+F, Alt+←, zoom…) are turned
    //! off. Text editing keys (Ctrl+A/C/V/X/Z) are not browser accelerators and
    //! keep working. Debug builds keep the accelerators so F12 opens DevTools.
    //! The frontend blocks the same keys and menus too (`lib/browserKeys.ts`).

    use tauri::WebviewWindow;
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings3;
    use windows_core::Interface;

    pub fn no_browser_ui(win: &WebviewWindow) {
        let applied = win.with_webview(|webview| {
            // SAFETY: plain COM calls on the webview's own (UI) thread, which
            // is where `with_webview` runs this closure.
            let result = unsafe {
                webview
                    .controller()
                    .CoreWebView2()
                    .and_then(|core| core.Settings())
                    .and_then(|settings| {
                        settings.SetAreDefaultContextMenusEnabled(false)?;
                        settings
                            .cast::<ICoreWebView2Settings3>()?
                            .SetAreBrowserAcceleratorKeysEnabled(cfg!(debug_assertions))
                    })
            };
            if let Err(e) = result {
                eprintln!("pastetense: WebView2 settings: {e}");
            }
        });
        if let Err(e) = applied {
            eprintln!("pastetense: WebView2 settings: {e}");
        }
    }
}

/// Shows the panel near the mouse cursor. `view` is "list" or "settings".
pub fn show(app: &AppHandle, view: &str) {
    let Some(win) = window(app) else { return };
    if !win.is_visible().unwrap_or(false) {
        *lock(&app.state::<AppState>().prev_app) = platform::frontmost_app();
        crate::placement::position_near_cursor(app, &win);
    }
    #[cfg(target_os = "macos")]
    let shown = macos::show(app);
    #[cfg(not(target_os = "macos"))]
    let shown = false;
    if !shown {
        let _ = win.show();
        let _ = win.set_focus();
    }
    let _ = app.emit_to(LABEL, PANEL_SHOWN, view);
}

pub fn hide(app: &AppHandle) {
    hide_window(app);
    let _ = app.emit_to(LABEL, PANEL_HIDDEN, ());
}

fn hide_window(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    if macos::hide(app) {
        return;
    }
    if let Some(win) = window(app) {
        let _ = win.hide();
    }
}

pub fn toggle(app: &AppHandle) {
    match window(app) {
        Some(win) if win.is_visible().unwrap_or(false) && win.is_focused().unwrap_or(false) => {
            hide(app);
        }
        Some(_) => show(app, "list"),
        None => {}
    }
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

/// Hides the panel, returns focus to the previous app and (optionally) sends Cmd/Ctrl+V.
/// Blocking: call from a worker thread.
pub fn hide_restore_and_paste(app: &AppHandle, send_keys: bool) -> Result<bool, String> {
    let prev = lock(&app.state::<AppState>().prev_app).take();

    #[cfg(target_os = "macos")]
    if macos::is_panel() {
        // The previous app is still the active app: just give key status back.
        let handle = app.clone();
        on_main(app, move || hide(&handle));
        if !send_keys {
            return Ok(false);
        }
        std::thread::sleep(PANEL_PASTE_DELAY);
        on_main(app, send_paste_shortcut).unwrap_or_else(|| Err("timeout".into()))?;
        return Ok(true);
    }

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

    #[cfg(windows)]
    {
        // Paste only once the remembered window is really in front, so the
        // keystroke cannot land somewhere else.
        if let Some(prev) = prev {
            if !platform::wait_foreground(prev, FOREGROUND_TIMEOUT) {
                return Err("貼り付け先のウィンドウに戻れませんでした".into());
            }
        }
    }
    #[cfg(not(windows))]
    std::thread::sleep(RESTORE_DELAY);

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
    let mut enigo = match Enigo::new(&settings) {
        Ok(enigo) => enigo,
        // enigo refuses outright without Accessibility trust; post the events
        // ourselves, since a scoped permission may still let them through.
        #[cfg(target_os = "macos")]
        Err(enigo::NewConError::NoPermission) => return platform::post_paste_keystroke(),
        Err(e) => return Err(e.to_string()),
    };

    #[cfg(target_os = "macos")]
    let (modifier, v) = (Key::Meta, Key::Unicode('v'));
    #[cfg(windows)]
    let (modifier, v) = (Key::Control, Key::V);
    #[cfg(not(any(target_os = "macos", windows)))]
    let (modifier, v) = (Key::Control, Key::Unicode('v'));

    // After Shift+Enter or Shift+click the user is mostly still holding Shift,
    // which Windows adds to the keys we send. Ctrl+Shift+V is not a paste
    // everywhere, and by default it is the shortcut that opens the panel.
    // (macOS events say which modifiers they have.)
    #[cfg(windows)]
    for shift in platform::held_shift_keys() {
        enigo
            .key(shift, Direction::Release)
            .map_err(|e| e.to_string())?;
    }

    enigo
        .key(modifier, Direction::Press)
        .map_err(|e| e.to_string())?;
    let clicked = enigo.key(v, Direction::Click).map_err(|e| e.to_string());
    enigo
        .key(modifier, Direction::Release)
        .map_err(|e| e.to_string())?;
    clicked
}

#[cfg(target_os = "macos")]
mod macos {
    //! Non-activating NSPanel via `tauri-nspanel`.

    use std::sync::atomic::{AtomicBool, Ordering};

    use tauri::{AppHandle, WebviewWindow};
    use tauri_nspanel::{
        tauri_panel, CollectionBehavior, ManagerExt, PanelLevel, StyleMask, WebviewWindowExt,
    };

    use super::LABEL;

    tauri_panel! {
        panel!(PastetensePanel {
            config: {
                // Must become key so the webview receives keyboard input,
                // without becoming main or activating the app.
                can_become_key_window: true,
                can_become_main_window: false,
                is_floating_panel: true
            }
        })
    }

    static ACTIVE: AtomicBool = AtomicBool::new(false);

    pub fn is_panel() -> bool {
        ACTIVE.load(Ordering::Acquire)
    }

    /// Converts the panel window in place. Leaves the regular window untouched on failure.
    pub fn convert(win: &WebviewWindow) {
        let panel = match win.to_panel::<PastetensePanel<tauri::Wry>>() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("pastetense: NSPanel conversion failed, using a regular window: {e}");
                return;
            }
        };
        if let Err(e) = panel.add_style_mask(StyleMask::empty().nonactivating_panel().value()) {
            eprintln!("pastetense: non-activating style rejected, using a regular window: {e}");
            // Undo the class change so tao keeps managing a plain NSWindow.
            let _ = panel.to_window();
            return;
        }
        panel.set_collection_behavior(
            CollectionBehavior::new()
                .can_join_all_spaces()
                .full_screen_auxiliary()
                .ignores_cycle()
                .value(),
        );
        // Above the menu bar and floating windows (status level).
        panel.set_level(PanelLevel::MainMenu.value() + 1);
        panel.set_floating_panel(true);
        panel.set_hides_on_deactivate(false);
        panel.set_works_when_modal(true);
        // The rounded shape and shadow are drawn by CSS inside a transparent margin.
        panel.set_has_shadow(false);
        panel.set_opaque(false);
        ACTIVE.store(true, Ordering::Release);
    }

    /// Orders the panel front and makes it key without activating the app.
    pub fn show(app: &AppHandle) -> bool {
        if !is_panel() {
            return false;
        }
        match app.get_webview_panel(LABEL) {
            Ok(panel) => {
                panel.show_and_make_key();
                true
            }
            Err(_) => false,
        }
    }

    pub fn hide(app: &AppHandle) -> bool {
        if !is_panel() {
            return false;
        }
        match app.get_webview_panel(LABEL) {
            Ok(panel) => {
                panel.hide();
                true
            }
            Err(_) => false,
        }
    }
}

/// Sends real keys: `cargo test -- --ignored --test-threads=1 panel::tests` (CI does).
#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use ::windows::core::w;
    use ::windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, MOD_CONTROL, MOD_SHIFT, VK_V,
    };
    use ::windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, PeekMessageW, HWND_MESSAGE, MSG, PM_REMOVE, WINDOW_EX_STYLE, WINDOW_STYLE,
        WM_HOTKEY,
    };
    use enigo::{Direction, Enigo, Key, Keyboard, Settings};

    const CTRL_V: i32 = 1;
    const CTRL_SHIFT_V: i32 = 2;

    /// The next of our two shortcuts that the system sees.
    fn next_shortcut() -> Option<i32> {
        let mut msg = MSG::default();
        for _ in 0..400 {
            // SAFETY: only takes messages of this thread.
            if unsafe { PeekMessageW(&mut msg, None, WM_HOTKEY, WM_HOTKEY, PM_REMOVE) }.as_bool() {
                return Some(msg.wParam.0 as i32);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    /// After Shift+Enter the user is still holding Shift when the paste
    /// shortcut is sent. Both shortcuts are registered as global ones here, so
    /// that nothing is typed into the app in front.
    #[test]
    #[ignore]
    fn a_held_shift_does_not_get_into_the_paste_shortcut() {
        // SAFETY: a system window class; gone with this thread.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .unwrap();
        for (id, modifiers) in [
            (CTRL_V, MOD_CONTROL),
            (CTRL_SHIFT_V, MOD_CONTROL | MOD_SHIFT),
        ] {
            // SAFETY: gone with the window.
            unsafe { RegisterHotKey(Some(window), id, modifiers, u32::from(VK_V.0)) }.unwrap();
        }
        let mut user = Enigo::new(&Settings::default()).unwrap();
        for held in [None, Some(Key::LShift), Some(Key::RShift)] {
            if let Some(shift) = held {
                user.key(shift, Direction::Press).unwrap();
            }
            send_paste_shortcut().unwrap();
            if let Some(shift) = held {
                user.key(shift, Direction::Release).unwrap();
            }
            assert_eq!(next_shortcut(), Some(CTRL_V), "held: {held:?}");
        }
    }
}
