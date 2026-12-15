//! Windows: clipboard sequence number, exclusion formats, foreground window.

use std::ffi::c_void;

use ::windows::core::w;
use ::windows::Win32::Foundation::{HGLOBAL, HWND};
use ::windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW,
};
use ::windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use ::windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
};

pub fn change_count() -> Option<i64> {
    // SAFETY: no preconditions.
    Some(i64::from(unsafe { GetClipboardSequenceNumber() }))
}

/// Honors the formats documented in "Clipboard Formats > Cloud Clipboard and Clipboard History Formats".
pub fn is_sensitive() -> bool {
    unsafe {
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        if exclude != 0 && IsClipboardFormatAvailable(exclude).is_ok() {
            return true;
        }
        let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        if history != 0 && IsClipboardFormatAvailable(history).is_ok() {
            // Present with DWORD 0 => do not keep in history. If we cannot read it, be conservative.
            return read_dword_format(history).is_none_or(|v| v == 0);
        }
        false
    }
}

/// Reads a DWORD stored in a clipboard format. Opens and closes the clipboard.
fn read_dword_format(format: u32) -> Option<u32> {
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
        if unsafe { GlobalSize(hglobal) } < std::mem::size_of::<u32>() {
            return None;
        }
        let ptr = unsafe { GlobalLock(hglobal) } as *const u32;
        if ptr.is_null() {
            return None;
        }
        let v = unsafe { ptr.read_unaligned() };
        let _ = unsafe { GlobalUnlock(hglobal) };
        Some(v)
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
