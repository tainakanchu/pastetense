//! Thin OS-specific helpers. Every backend exposes the same free functions:
//!
//! - `change_count()`: cheap clipboard change counter (`None` = not available, caller falls back to hashing)
//! - `is_sensitive()`: current clipboard is marked as password/transient/excluded by the source app
//! - `frontmost_app()` / `restore_app()`: remember and re-activate the app that had focus
//! - `accessibility_trusted(prompt)`: whether we may send synthetic key events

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
