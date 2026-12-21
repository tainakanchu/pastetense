//! Fallback for Linux and others: only enough to compile and run in development.

pub fn change_count() -> Option<i64> {
    None
}

use super::{Marker, SessionCallback, Snapshot, Snapshotted};
use zeroize::Zeroizing;

/// Only plain text is snapshotted here (development fallback).
pub type FlavorId = &'static str;
const TEXT: FlavorId = "text/plain;charset=utf-8";

pub fn snapshot(limit: usize) -> Result<Snapshotted, String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    let Ok(text) = cb.get_text().map(Zeroizing::new) else {
        return Ok(Snapshotted::Empty);
    };
    if text.len() > limit {
        return Ok(Snapshotted::TooLarge);
    }
    let bytes = Zeroizing::new(text.as_bytes().to_vec());
    Ok(Snapshotted::Taken(Snapshot {
        items: vec![vec![(TEXT, bytes)]],
    }))
}

/// The text of a snapshot (to mark the restore as our own write: no counter here).
pub fn snapshot_text(s: &Snapshot) -> Option<&str> {
    let (_, bytes) = s.items.first()?.iter().find(|(t, _)| *t == TEXT)?;
    std::str::from_utf8(bytes).ok()
}

pub fn restore(s: &Snapshot) -> Result<(), String> {
    let text = snapshot_text(s).ok_or("no text")?;
    arboard::Clipboard::new()
        .and_then(|mut cb| cb.set_text(text))
        .map_err(|e| e.to_string())
}

/// No marker conventions here: nothing is ever concealed, so nothing is held.
pub fn clipboard_marker() -> Marker {
    Marker::None
}

/// Never used (nothing is held here). Refuses rather than writing an unmarked
/// copy that the watcher would then record as an ordinary item.
pub fn write_concealed(_text: &str) -> Result<(), String> {
    Err("この環境では使えません".into())
}

/// No cheap type list here (X11 would need a round trip): let the worker try.
pub fn has_image() -> bool {
    true
}

/// HTML through arboard (X11 `text/html`) when offered; no RTF here.
pub fn read_formats() -> crate::formats::Formats {
    let html = arboard::Clipboard::new()
        .and_then(|mut cb| cb.get().html())
        .ok()
        .map(String::into_bytes);
    crate::formats::Formats::new(html, None)
}

/// Text and HTML (arboard offers both targets); RTF is not written here.
pub fn write_rich(text: &str, formats: &crate::formats::Formats) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    match formats
        .html
        .as_deref()
        .and_then(|b| std::str::from_utf8(b).ok())
    {
        Some(html) => cb.set().html(html, Some(text)),
        None => cb.set_text(text),
    }
    .map_err(|e| e.to_string())
}

pub fn read_image() -> Option<crate::images::ClipImage> {
    super::arboard_read_image()
}

pub fn write_image(png: &[u8]) -> Result<(), String> {
    super::arboard_write_image(png)
}

pub fn watch_lock_and_sleep(_on_event: SessionCallback) {}

/// No source app detection here (development fallback).
pub fn source_app() -> Option<crate::apps::App> {
    None
}

pub fn frontmost_app() -> Option<i64> {
    None
}

pub fn restore_app(_app: i64) {}

pub fn accessibility_trusted(_prompt: bool) -> bool {
    true
}
