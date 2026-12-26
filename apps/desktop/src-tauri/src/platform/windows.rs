//! Windows: clipboard sequence number, exclusion formats, foreground window.

use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard, OnceLock};

use ::windows::core::w;
use ::windows::Win32::Foundation::{
    GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use ::windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardOwner,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use ::windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use ::windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LSHIFT, VK_RSHIFT};
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
    GetMessageW, GetWindowThreadProcessId, RegisterClassW, SetForegroundWindow, TranslateMessage,
    HWND_MESSAGE, MSG, PBT_APMSUSPEND, WINDOW_EX_STYLE, WINDOW_STYLE, WM_POWERBROADCAST,
    WM_WTSSESSION_CHANGE, WNDCLASSW, WTS_SESSION_LOCK,
};
use zeroize::Zeroizing;

use super::markers::{classify_windows, HistoryFlag, Marker, MarkerChanged};
use super::{SessionCallback, Snapshot, Snapshotted};
use crate::formats::{self, Formats, MAX_FORMAT_BYTES};
use crate::images::{self, ClipImage};
use crate::state::lock;

pub fn change_count() -> Option<i64> {
    // SAFETY: no preconditions.
    Some(i64::from(unsafe { GetClipboardSequenceNumber() }))
}

fn exclude_format() -> u32 {
    // SAFETY: no preconditions; 0 on failure.
    unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) }
}

/// Honors the formats documented in "Clipboard Formats > Cloud Clipboard and Clipboard History Formats".
/// With the exclude marker present nothing else is opened or read. An app that
/// is still writing may not have set its marker yet: [`read_text`] looks again.
pub fn clipboard_marker() -> Marker {
    marker_by(|format| with_clipboard_data(format, dword))
}

/// `read` gets the DWORD of a format.
fn marker_by(read: impl FnOnce(u32) -> Option<u32>) -> Marker {
    if available(exclude_format()) {
        return classify_windows(true, HistoryFlag::Absent);
    }
    // SAFETY: as in `exclude_format`.
    let history = unsafe { RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")) };
    let flag = if available(history) {
        read(history).map_or(HistoryFlag::Unreadable, HistoryFlag::Value)
    } else {
        HistoryFlag::Absent
    };
    classify_windows(false, flag)
}

fn dword(b: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?))
}

/// The text (if any) of a copy whose marker is `marker`. Both are looked at
/// while we have the clipboard open, so the app that wrote them is done: a
/// marker set after the text is not missed, and a marked text not read.
pub fn read_text(marker: Marker) -> Result<Option<String>, MarkerChanged> {
    let Some(open) = open_clipboard() else {
        return Ok(None);
    };
    if marker_by(|format| open.read(format, dword)) != marker {
        return Err(MarkerChanged);
    }
    Ok(open.read(CF_UNICODETEXT, |b| {
        let units = b
            .chunks_exact(2)
            .map(|u| u16::from_le_bytes([u[0], u[1]]))
            .take_while(|&u| u != 0);
        // Room for the longest UTF-8 form: growing would leave copies of a
        // secret to hold behind in memory.
        let mut text = String::with_capacity(b.len() / 2 * 3);
        text.extend(char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
        Some(text)
    }))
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
    let _turn = lock(&TURN);
    super::arboard_read_image()
}

/// The PNG as it is, and CF_DIBV5 for apps that do not read "PNG". Not through
/// arboard, which encodes the PNG again with the clipboard open: for a photo
/// that locks every other app out for a few hundred milliseconds.
pub fn write_image(png: &[u8]) -> Result<(), String> {
    let dib = images::dibv5(&images::decode_for_paste(png)?);
    write_formats(&[(png_format(), png), (CF_DIBV5, &dib)])
}

const CF_UNICODETEXT: u32 = 13;

fn html_format() -> u32 {
    // SAFETY: no preconditions; 0 on failure.
    unsafe { RegisterClipboardFormatW(w!("HTML Format")) }
}

fn rtf_format() -> u32 {
    // SAFETY: as above.
    unsafe { RegisterClipboardFormatW(w!("Rich Text Format")) }
}

/// "HTML Format" (CF_HTML; its header is taken off, see `formats`) and
/// "Rich Text Format", each when present and within the size limit (checked
/// on the clipboard block before copying).
pub fn read_formats() -> Formats {
    let read = |format: u32| {
        if !available(format) {
            return None;
        }
        // CF_HTML carries a header of a few hundred bytes on top of the HTML.
        with_clipboard_data(format, |b| {
            (b.len() <= MAX_FORMAT_BYTES + 1024).then(|| b.to_vec())
        })
    };
    let html = read(html_format()).and_then(|raw| formats::cf_html_extract(&raw));
    let rtf = read(rtf_format()).map(formats::trim_rtf);
    Formats::new(html, rtf)
}

/// Text (CF_UNICODETEXT), "HTML Format" and "Rich Text Format" in one
/// clipboard transaction, so the target app can pick the richest it reads.
pub fn write_rich(text: &str, f: &Formats) -> Result<(), String> {
    let mut entries: Vec<(u32, Vec<u8>)> = Vec::with_capacity(3);
    let wide: Vec<u8> = text
        .encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect();
    entries.push((CF_UNICODETEXT, wide));
    if let Some(html) = &f.html {
        let format = html_format();
        if format != 0 {
            let mut data = formats::cf_html_wrap(html);
            data.push(0);
            entries.push((format, data));
        }
    }
    if let Some(rtf) = &f.rtf {
        let format = rtf_format();
        if format != 0 {
            let mut data = rtf.clone();
            data.push(0);
            entries.push((format, data));
        }
    }
    write_formats(&entries)
}

/// Replaces what is on the clipboard with `entries` in one transaction. The
/// first is required; a later one the system refuses is left out.
fn write_formats<B: AsRef<[u8]>>(entries: &[(u32, B)]) -> Result<(), String> {
    let _open = open_clipboard().ok_or("クリップボードを開けません")?;
    // SAFETY: the clipboard is open.
    unsafe { EmptyClipboard() }.map_err(|e| e.to_string())?;
    for (i, (format, bytes)) in entries.iter().enumerate() {
        if let Err(e) = set_clipboard_bytes(*format, bytes.as_ref()) {
            if i == 0 {
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Copies `bytes` into a fresh movable block and hands it to the clipboard
/// (which must be open). The block is freed here if the system refuses it.
fn set_clipboard_bytes(format: u32, bytes: &[u8]) -> Result<(), String> {
    // SAFETY: a fresh block of the right size, filled while locked; ownership
    // passes to the system on success, else it is freed here.
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).map_err(|e| e.to_string())?;
        let ptr = GlobalLock(mem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err("GlobalLock failed".into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(mem);
        if let Err(e) = SetClipboardData(format, Some(HANDLE(mem.0))) {
            let _ = GlobalFree(Some(mem));
            return Err(e.to_string());
        }
    }
    Ok(())
}

/// Writes `text` marked as excluded from monitoring and from clipboard history,
/// so clipboard managers (and we ourselves) do not record or read it.
pub fn write_concealed(text: &str) -> Result<(), String> {
    use arboard::SetExtWindows;
    let _turn = lock(&TURN);
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    cb.set()
        .exclude_from_monitoring()
        .exclude_from_history()
        .text(text)
        .map_err(|e| e.to_string())
}

/// Clipboard format id (standard or registered; registered ids are stable for the session).
pub type FlavorId = u32;

/// Our threads take turns at the clipboard, arboard calls included (see
/// `platform::exclusive`), because Windows would not keep those apart: it only
/// refuses an opener whose *window* is not the one that has the clipboard
/// open, and arboard opens it without a window. A second thread then takes the
/// clipboard over from the first and, by closing it, makes the first one's
/// next call fail with ERROR_CLIPBOARD_NOT_OPEN (1418).
pub(super) static TURN: Mutex<()> = Mutex::new(());

/// The clipboard while this thread has it open. Closed on drop, before the
/// window goes and the turn ends.
struct Opened {
    _owner: Option<OwnerWindow>,
    _turn: MutexGuard<'static, ()>,
}

impl Opened {
    /// Hands `f` the bytes of `format` while they are locked.
    fn read<T>(&self, format: u32, f: impl FnOnce(&[u8]) -> Option<T>) -> Option<T> {
        // SAFETY: the clipboard is open; the handle stays owned by it.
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
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: opened by this thread (a `MutexGuard` cannot move to another).
        let _ = unsafe { CloseClipboard() };
    }
}

/// A message-only window to open the clipboard with, destroyed on drop. The
/// clipboard keeps its content without it.
struct OwnerWindow(HWND);

impl OwnerWindow {
    fn new() -> Option<Self> {
        // SAFETY: a system window class, no callbacks of ours.
        unsafe {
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
        .ok()
        .map(Self)
    }
}

impl Drop for OwnerWindow {
    fn drop(&mut self) {
        // SAFETY: created by this thread.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// Opens the clipboard, retrying briefly while another process holds it.
///
/// Always with a window of our own, for the sake of other processes that open
/// it without one (any that uses arboard, password managers included): they
/// could cut our writes short, and we theirs just by reading, between the text
/// and its "do not record" marker for example.
fn open_clipboard() -> Option<Opened> {
    let turn = lock(&TURN);
    let owner = OwnerWindow::new();
    for _ in 0..5 {
        // SAFETY: closed by `Opened`.
        if unsafe { OpenClipboard(owner.as_ref().map(|w| w.0)) }.is_ok() {
            return Some(Opened {
                _owner: owner,
                _turn: turn,
            });
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    None
}

/// Copies the bytes of every memory-backed format (see `restore::windows_restorable`),
/// exclusion markers included, so they are kept on restore.
pub fn snapshot(limit: usize) -> Result<Snapshotted, String> {
    let _open = open_clipboard().ok_or("クリップボードを開けません")?;
    let mut present = Vec::new();
    let mut format = 0;
    loop {
        // SAFETY: the clipboard is open.
        format = unsafe { EnumClipboardFormats(format) };
        if format == 0 {
            break;
        }
        present.push(format);
    }
    let mut flavors = Vec::new();
    let mut total = 0usize;
    for &format in &present {
        if !crate::restore::windows_restorable(format, &present) {
            continue;
        }
        // SAFETY: the clipboard is open; the handle stays owned by the clipboard.
        let Ok(handle) = (unsafe { GetClipboardData(format) }) else {
            continue;
        };
        let hglobal = HGLOBAL(handle.0);
        // SAFETY: memory-backed formats only (see above).
        let size = unsafe { GlobalSize(hglobal) };
        if size == 0 {
            continue;
        }
        total = total.saturating_add(size);
        if total > limit {
            return Ok(Snapshotted::TooLarge);
        }
        // SAFETY: as above; unlocked right after copying.
        let ptr = unsafe { GlobalLock(hglobal) } as *const u8;
        if ptr.is_null() {
            continue;
        }
        // SAFETY: the locked block is `size` bytes.
        let bytes = Zeroizing::new(unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec());
        let _ = unsafe { GlobalUnlock(hglobal) };
        flavors.push((format, bytes));
    }
    Ok(if flavors.is_empty() {
        Snapshotted::Empty
    } else {
        Snapshotted::Taken(Snapshot {
            items: vec![flavors],
        })
    })
}

/// Writes every format of a snapshot back (one clipboard transaction).
pub fn restore(s: &Snapshot) -> Result<(), String> {
    let _open = open_clipboard().ok_or("クリップボードを開けません")?;
    // SAFETY: the clipboard is open.
    unsafe { EmptyClipboard() }.map_err(|e| e.to_string())?;
    for (format, bytes) in s.items.iter().flatten() {
        let _ = set_clipboard_bytes(*format, bytes);
    }
    Ok(())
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

/// Opens the clipboard, hands `f` the bytes of `format` while locked, closes it.
fn with_clipboard_data<T>(format: u32, f: impl FnOnce(&[u8]) -> Option<T>) -> Option<T> {
    open_clipboard()?.read(format, f)
}

/// The app a copy came from: the clipboard owner window's process (the
/// foreground window when there is no owner), as its executable file name and
/// FileDescription. Never ourselves. Only called when the sequence number moved.
pub fn source_app() -> Option<crate::apps::App> {
    // SAFETY: plain queries; a null / stale HWND just fails.
    let pid = unsafe {
        let owner = GetClipboardOwner()
            .ok()
            .filter(|h| !h.0.is_null())
            .unwrap_or_else(|| GetForegroundWindow());
        if owner.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(owner, Some(&mut pid as *mut u32));
        pid
    };
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    let path = process_image_path(pid)?;
    let id = path
        .rsplit(['\\', '/'])
        .next()
        .filter(|n| !n.is_empty())?
        .to_string();
    let name = file_description(&path).unwrap_or_else(|| id.clone());
    Some(crate::apps::App { id, name })
}

/// Full path of a process's executable (limited query rights: works for
/// elevated processes too, as long as they run in this session).
fn process_image_path(pid: u32) -> Option<String> {
    use ::windows::core::PWSTR;
    use ::windows::Win32::Foundation::CloseHandle;
    use ::windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: the handle is closed below; the buffer outlives the call.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let res = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        res.ok()?;
        Some(String::from_utf16_lossy(buf.get(..len as usize)?))
    }
}

/// FileDescription of an executable's version resource, cached per path
/// (reading the resource is a file read; copies come from few apps).
fn file_description(path: &str) -> Option<String> {
    use std::collections::HashMap;
    static CACHE: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);
    let mut cache = lock(&CACHE);
    let map = cache.get_or_insert_with(HashMap::new);
    if let Some(hit) = map.get(path) {
        return hit.clone();
    }
    let found = read_file_description(path);
    if map.len() >= 64 {
        map.clear();
    }
    map.insert(path.to_string(), found.clone());
    found
}

fn read_file_description(path: &str) -> Option<String> {
    use ::windows::core::PCWSTR;
    use ::windows::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let file = wide(path);
    // SAFETY: `buf` is sized as asked and outlives every pointer into it;
    // lengths come from the API (bytes for the translation table, WCHARs for strings).
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(file.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(file.as_ptr()), None, size, buf.as_mut_ptr().cast()).ok()?;
        let query = |sub: &str| -> Option<(*const u8, u32)> {
            let sub = wide(sub);
            let mut ptr: *mut c_void = std::ptr::null_mut();
            let mut len = 0u32;
            let ok = VerQueryValueW(
                buf.as_ptr().cast(),
                PCWSTR(sub.as_ptr()),
                &mut ptr,
                &mut len,
            );
            (ok.as_bool() && !ptr.is_null() && len > 0).then_some((ptr as *const u8, len))
        };
        let mut langs: Vec<(u16, u16)> = Vec::new();
        if let Some((ptr, len)) = query("\\VarFileInfo\\Translation") {
            let pairs = std::slice::from_raw_parts(ptr as *const u16, (len / 2) as usize);
            langs.extend(pairs.chunks_exact(2).map(|p| (p[0], p[1])));
        }
        langs.extend([(0x0409, 0x04b0), (0x0409, 0x04e4)]);
        for (lang, cp) in langs {
            let sub = format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\FileDescription");
            if let Some((ptr, len)) = query(&sub) {
                let chars = std::slice::from_raw_parts(ptr as *const u16, len as usize);
                let text = String::from_utf16_lossy(chars);
                let text = text.trim_end_matches('\0').trim();
                if !text.is_empty() {
                    return Some(text.to_string());
                }
            }
        }
        None
    }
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

/// The Shift keys that are down right now.
pub fn held_shift_keys() -> impl Iterator<Item = enigo::Key> {
    [
        (VK_LSHIFT, enigo::Key::LShift),
        (VK_RSHIFT, enigo::Key::RShift),
    ]
    .into_iter()
    // SAFETY: no preconditions. The top bit means "down".
    .filter(|(vk, _)| unsafe { GetAsyncKeyState(i32::from(vk.0)) } < 0)
    .map(|(_, key)| key)
}

pub fn accessibility_trusted(_prompt: bool) -> bool {
    true
}

/// These replace what is on the real clipboard:
/// `cargo test -- --ignored --test-threads=1 platform::windows` (CI does).
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    /// Opens the clipboard as any app may, with a window or without. Close it
    /// on the same thread.
    fn open_like_an_app(window: Option<&OwnerWindow>) {
        for _ in 0..100 {
            // SAFETY: closed by the caller.
            if unsafe { OpenClipboard(window.map(|w| w.0)) }.is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the clipboard stays busy");
    }

    /// False if someone else took the clipboard over since it was opened.
    fn close_like_an_app() -> bool {
        // SAFETY: fails if this thread does not have it open.
        unsafe { CloseClipboard() }.is_ok()
    }

    /// Runs `f` while another thread keeps calling `look`.
    fn while_watched<T>(look: impl Fn() + Sync, f: impl FnOnce() -> T) -> T {
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    look();
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            // On a panic too, or the scope would never end.
            let _stop = Stop(&stop);
            f()
        })
    }

    /// Opens the clipboard without a window.
    fn arboard_text() -> Option<String> {
        arboard::Clipboard::new()
            .and_then(|mut cb| cb.get_text())
            .ok()
    }

    /// Our own watcher used to cut image writes short ("clipboard not open",
    /// 1418). It waits for its turn now; other processes do not.
    #[test]
    #[ignore]
    fn an_image_is_written_whole_while_others_look() {
        let img = images::tests::sample(800, 600, 1);
        let png = images::tests::png_of(&img);
        while_watched(
            || {
                arboard_text();
            },
            || {
                for i in 0..10 {
                    assert_eq!(write_image(&png), Ok(()), "write {i}");
                }
            },
        );
        // Blocks on the clipboard may be padded at the end.
        let starts_with = |format: u32, bytes: &[u8]| {
            with_clipboard_data(format, |b| Some(b.starts_with(bytes))) == Some(true)
        };
        assert!(starts_with(png_format(), &png), "the stored file as it is");
        assert!(starts_with(CF_DIBV5, &images::dibv5(&img)));
    }

    /// arboard has the clipboard open, without a window, for as long as it
    /// takes to decode an image.
    #[test]
    #[ignore]
    fn our_threads_wait_for_each_other() {
        use crate::commands::{OsWriter, TextWriter};
        let writes: [fn() -> Result<(), String>; 2] = [
            || OsWriter.text("x"),
            || write_rich("x", &Formats::default()),
        ];
        for write in writes {
            let (opened, is_open) = mpsc::channel();
            let reader = std::thread::spawn(move || {
                super::super::exclusive(|| {
                    open_like_an_app(None);
                    opened.send(()).unwrap();
                    // Longer than anyone keeps trying to open it.
                    std::thread::sleep(Duration::from_millis(150));
                    close_like_an_app()
                })
            });
            is_open.recv().unwrap();
            assert_eq!(write(), Ok(()));
            assert!(reader.join().unwrap(), "cut short");
        }
    }

    #[test]
    #[ignore]
    fn text_is_read_as_it_was_written() {
        for text in ["", "a", "日本語 🎉\r\n2 行目", "\u{0}cut"] {
            write_rich(text, &Formats::default()).unwrap();
            let expected = text.split('\0').next().map(String::from);
            assert_eq!(read_text(Marker::None), Ok(expected), "{text:?}");
        }
        write_formats(&[(CF_DIBV5, images::dibv5(&images::tests::sample(2, 2, 1)))]).unwrap();
        assert_eq!(read_text(Marker::None), Ok(None), "an image has no text");
    }

    /// Password managers write the text first and the marker after it, some
    /// without a window (arboard). We look in between.
    #[test]
    #[ignore]
    fn a_marker_set_after_the_text_is_not_missed() {
        for with_window in [true, false] {
            let (wrote_text, text_is_there) = mpsc::channel();
            let (looked, was_looked_at) = mpsc::channel();
            let app = std::thread::spawn(move || {
                let window = with_window.then(OwnerWindow::new).flatten();
                open_like_an_app(window.as_ref());
                // SAFETY: the clipboard is open.
                unsafe { EmptyClipboard() }.unwrap();
                set_clipboard_bytes(CF_UNICODETEXT, b"p\0w\0\0\0").unwrap();
                wrote_text.send(()).unwrap();
                was_looked_at.recv().unwrap();
                // Time for `read_text` to try while we still have it open.
                std::thread::sleep(Duration::from_millis(5));
                let marked = set_clipboard_bytes(exclude_format(), &[0; 4]);
                close_like_an_app() && marked.is_ok()
            });
            text_is_there.recv().unwrap();
            assert_eq!(clipboard_marker(), Marker::None, "not there yet");
            looked.send(()).unwrap();
            let read = loop {
                match read_text(Marker::None) {
                    // Still busy.
                    Ok(None) => continue,
                    read => break read,
                }
            };
            assert_eq!(read, Err(MarkerChanged), "window: {with_window}");
            assert!(app.join().unwrap(), "we cut the other app short");
            assert_eq!(clipboard_marker(), Marker::Skip);
        }
    }

    #[test]
    #[ignore]
    fn our_own_concealed_text_is_never_read_as_a_normal_copy() {
        let reads = Mutex::new(Vec::new());
        while_watched(
            || {
                if let Ok(Some(text)) = read_text(Marker::None) {
                    lock(&reads).push(text);
                }
            },
            || {
                for i in 0..100 {
                    assert_eq!(write_concealed("s3cret"), Ok(()), "write {i}");
                }
            },
        );
        assert!(!lock(&reads).iter().any(|t| t == "s3cret"));
    }
}
