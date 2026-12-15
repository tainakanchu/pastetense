//! Thin OS-specific helpers. Every backend exposes the same free functions:
//!
//! - `change_count()`: cheap clipboard change counter (`None` = not available, caller falls back to hashing)
//! - `clipboard_marker()`: whether the source app marked the copy as password/transient/excluded
//!   (see `markers` for which of those may be held in memory)
//! - `write_concealed(text)`: put text on the clipboard with the same "do not record" markers
//! - `watch_lock_and_sleep(cb)`: call `cb` when the screen locks or the machine goes to sleep
//! - `frontmost_app()` / `restore_app()`: remember and re-activate the app that had focus
//! - `accessibility_trusted(prompt)`: whether we may send synthetic key events

pub mod markers;
pub use markers::Marker;

/// Called from OS notification threads.
pub type SessionCallback = std::sync::Arc<dyn Fn() + Send + Sync>;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::*;

#[cfg(not(any(target_os = "macos", windows)))]
mod other;
#[cfg(not(any(target_os = "macos", windows)))]
pub use other::*;
