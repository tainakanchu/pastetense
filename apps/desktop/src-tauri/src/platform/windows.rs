//! Windows: clipboard sequence number, exclusion formats, foreground window.

use std::ffi::c_void;
use std::sync::OnceLock;

use ::windows::core::w;
use ::windows::Win32::Foundation::{HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use ::windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW,
};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use ::windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetForegroundWindow, GetMessageW,
    GetWindowThreadProcessId, RegisterClassW, SetForegroundWindow, TranslateMessage, MSG,
    PBT_APMSUSPEND, WINDOW_EX_STYLE, WINDOW_STYLE, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE,
    WNDCLASSW, WTS_SESSION_LOCK,
};

use super::markers::{classify_windows, HistoryFlag, Marker};
use super::SessionCallback;
use crate::images::{self, ClipImage};

pub fn change_count() -> Option<i64> {
    // SAFETY: no preconditions.
    Some(i64::from(unsafe { GetClipboardSequenceNumber() }))
}

/// Honors the formats documented in "Clipboard Formats > Cloud Clipboard and Clipboard History Formats".
/// With the exclude marker present nothing else is opened or read.
pub fn clipboard_marker() -> Marker {
    unsafe {
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        if exclude != 0 && IsClipboardFormatAvailable(exclude).is_ok() {
            return classify_windows(true, HistoryFlag::Absent);
        }
        let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        let flag = if history != 0 && IsClipboardFormatAvailable(history).is_ok() {
            read_dword_format(history).map_or(HistoryFlag::Unreadable, HistoryFlag::Value)
        } else {
            HistoryFlag::Absent
        };
        classify_windows(false, flag)
    }
}

/// Standard formats an image can come in (`CF_BITMAP`, `CF_DIB`, `CF_DIBV5`).
const CF_BITMAP: u32 = 2;
const CF_DIB: u32 = 8;
const CF_DIBV5: u32 = 17;

fn png_format() -> u32 {
    // SAFETY: no preconditions; 0 on failure.
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

fn available(format: u32) -> bool {
    // SAFETY: no preconditions.
    format != 0 && unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

pub fn has_image() -> bool {
    [png_format(), CF_DIBV5, CF_DIB, CF_BITMAP]
        .into_iter()
        .any(available)
}

/// Prefers the "PNG" format (browsers, Snipping Tool, Office) as raw bytes;
/// otherwise checks the DIB header against the limits before arboard decodes it.
pub fn read_image() -> Option<ClipImage> {
    let png = png_format();
    if available(png) {
        return with_clipboard_data(png, |bytes| {
            Some(if bytes.len() as u64 > images::MAX_RGBA_BYTES {
                ClipImage::TooLarge
            } else {
                ClipImage::Png(bytes.to_vec())
            })
        });
    }
    let dib = if available(CF_DIBV5) {
        CF_DIBV5
    } else {
        CF_DIB
    };
    let dims = with_clipboard_data(dib, |b| {
        // BITMAPINFOHEADER: biSize u32, biWidth i32, biHeight i32 (negative = top-down).
        let w = i32::from_le_bytes(b.get(4..8)?.try_into().ok()?);
        let h = i32::from_le_bytes(b.get(8..12)?.try_into().ok()?);
        Some((w.unsigned_abs(), h.unsigned_abs()))
    });
    if let Some((w, h)) = dims {
        if !images::within_limits(w, h) {
            return Some(ClipImage::TooLarge);
        }
    }
    super::arboard_read_image()
}

/// arboard writes CF_DIBV5 and "PNG".
pub fn write_image(png: &[u8]) -> Result<(), String> {
    super::arboard_write_image(png)
}

/// Writes `text` marked as excluded from monitoring and from clipboard history,
/// so clipboard managers (and we ourselves) do not record or read it.
pub fn write_concealed(text: &str) -> Result<(), String> {
    use arboard::SetExtWindows;
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    cb.set()
        .exclude_from_monitoring()
        .exclude_from_history()
        .text(text)
        .map_err(|e| e.to_string())
}

static SESSION_CALLBACK: OnceLock<SessionCallback> = OnceLock::new();

/// A hidden top-level window on its own thread receives `WM_WTSSESSION_CHANGE`
/// (lock) and `WM_POWERBROADCAST` (suspend). Message-only windows would not get
/// the power broadcast.
pub fn watch_lock_and_sleep(on_event: SessionCallback) {
    if SESSION_CALLBACK.set(on_event).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("session-watch".into())
        .spawn(|| unsafe {
            let Ok(module) = GetModuleHandleW(None) else {
                return;
            };
            let instance = HINSTANCE(module.0);
            let class = w!("pastetense-session-watch");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(session_wndproc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                return;
            }
            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            ) else {
                return;
            };
            if let Err(e) = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) {
                eprintln!("pastetense: session notifications unavailable: {e}");
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
    if let Err(e) = spawned {
        eprintln!("pastetense: failed to start session watcher: {e}");
    }
}

extern "system" fn session_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let event = wparam.0 as u32;
    let fire = (msg == WM_WTSSESSION_CHANGE && event == WTS_SESSION_LOCK)
        || (msg == WM_POWERBROADCAST && event == PBT_APMSUSPEND);
    if fire {
        if let Some(cb) = SESSION_CALLBACK.get() {
            cb();
        }
    }
    // SAFETY: default handling for everything else.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Reads a DWORD stored in a clipboard format. Opens and closes the clipboard.
fn read_dword_format(format: u32) -> Option<u32> {
    with_clipboard_data(format, |b| {
        Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?))
    })
}

/// Opens the clipboard, hands `f` the bytes of `format` while locked, closes it.
fn with_clipboard_data<T>(format: u32, f: impl FnOnce(&[u8]) -> Option<T>) -> Option<T> {
    // The clipboard may be briefly held by another process; retry a few times.
    let mut opened = false;
    for _ in 0..5 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            opened = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if !opened {
        return None;
    }
    let value = (|| {
        let handle = unsafe { GetClipboardData(format) }.ok()?;
        let hglobal = HGLOBAL(handle.0);
        let size = unsafe { GlobalSize(hglobal) };
        let ptr = unsafe { GlobalLock(hglobal) } as *const u8;
        if ptr.is_null() {
            return None;
        }
        // SAFETY: the locked block is `size` bytes and stays valid until unlocked.
        let v = f(unsafe { std::slice::from_raw_parts(ptr, size) });
        let _ = unsafe { GlobalUnlock(hglobal) };
        v
    })();
    let _ = unsafe { CloseClipboard() };
    value
}

/// Returns the foreground HWND as an integer (unless it belongs to our process).
pub fn frontmost_app() -> Option<i64> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid as *mut u32));
        (pid != std::process::id()).then_some(hwnd.0 as isize as i64)
    }
}

pub fn restore_app(hwnd: i64) {
    let hwnd = HWND(hwnd as isize as *mut c_void);
    // SAFETY: a stale HWND just makes the call fail.
    let _ = unsafe { SetForegroundWindow(hwnd) };
}

/// Waits until `hwnd` is the foreground window, retrying `SetForegroundWindow`
/// once half-way. Returns false if it never came to the front within `timeout`.
pub fn wait_foreground(hwnd: i64, timeout: std::time::Duration) -> bool {
    let start = std::time::Instant::now();
    let target = HWND(hwnd as isize as *mut c_void);
    let mut retried = false;
    loop {
        // SAFETY: no preconditions.
        if unsafe { GetForegroundWindow() } == target {
            return true;
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return false;
        }
        if !retried && elapsed >= timeout / 2 {
            retried = true;
            // SAFETY: a stale HWND just makes the call fail.
            let _ = unsafe { SetForegroundWindow(target) };
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

pub fn accessibility_trusted(_prompt: bool) -> bool {
    true
}
