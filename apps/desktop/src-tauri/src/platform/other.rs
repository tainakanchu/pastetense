//! Fallback for Linux and others: only enough to compile and run in development.

pub fn change_count() -> Option<i64> {
    None
}

use super::{Marker, SessionCallback};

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

pub fn read_image() -> Option<crate::images::ClipImage> {
    super::arboard_read_image()
}

pub fn write_image(png: &[u8]) -> Result<(), String> {
    super::arboard_write_image(png)
}

pub fn watch_lock_and_sleep(_on_event: SessionCallback) {}

pub fn frontmost_app() -> Option<i64> {
    None
}

pub fn restore_app(_app: i64) {}

pub fn accessibility_trusted(_prompt: bool) -> bool {
    true
}
