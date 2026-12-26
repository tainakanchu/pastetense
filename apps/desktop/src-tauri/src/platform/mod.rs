//! Thin OS-specific helpers. Every backend exposes the same free functions:
//!
//! - `change_count()`: cheap clipboard change counter (`None` = not available, caller falls back to hashing)
//! - `clipboard_marker()`: whether the source app marked the copy as password/transient/excluded
//!   (see `markers` for which of those may be held in memory)
//! - `read_text(marker)` (Windows only, elsewhere arboard is used): the text, unless the copy no
//!   longer has that marker
//! - `write_concealed(text)`: put text on the clipboard with the same "do not record" markers
//! - `read_formats()`: HTML / RTF next to the text (see `crate::formats`; each within its size limit)
//! - `write_rich(text, formats)`: text plus its HTML / RTF in one clipboard write
//! - `has_image()`: cheap check (type list only) whether the clipboard may hold an image
//! - `read_image()`: the clipboard image, preferably as the source's own PNG (no decode here)
//! - `write_image(png)`: put an image on the clipboard
//! - `snapshot(limit)` / `restore(snapshot)`: copy every item and type of the clipboard into memory
//!   and write it back (restore after paste, see `crate::restore`); `FlavorId` names a type
//! - `watch_lock_and_sleep(cb)`: call `cb` when the screen locks or the machine goes to sleep
//! - `source_app()`: the app the current copy came from (bundle id / exe name; `None` if unknown or us)
//! - `frontmost_app()` / `restore_app()`: remember and re-activate the app that had focus
//! - `accessibility_trusted(prompt)`: whether we may send synthetic key events (always true off macOS,
//!   so the permission banner never shows there)

pub mod markers;
pub use markers::{Marker, MarkerChanged};

/// Called from OS notification threads.
pub type SessionCallback = std::sync::Arc<dyn Fn() + Send + Sync>;

#[cfg(not(target_os = "macos"))]
use crate::images::{self, ClipImage};

use zeroize::Zeroizing;

/// The whole clipboard, in memory only: per pasteboard item, each type with its
/// bytes (wiped on drop). Deliberately not `Debug`: it is never logged.
#[derive(Default)]
pub struct Snapshot {
    pub items: Vec<Vec<(FlavorId, Zeroizing<Vec<u8>>)>>,
}

pub enum Snapshotted {
    Taken(Snapshot),
    /// Nothing (readable) on the clipboard.
    Empty,
    /// Over the size limit: not kept.
    TooLarge,
}

impl Snapshotted {
    pub fn kind(&self) -> crate::restore::SnapshotKind {
        use crate::restore::SnapshotKind;
        match self {
            Self::Taken(_) => SnapshotKind::Taken,
            Self::Empty => SnapshotKind::Empty,
            Self::TooLarge => SnapshotKind::TooLarge,
        }
    }
}

/// Runs `f`, which uses arboard, while no other thread of ours has the
/// clipboard open. Only Windows needs this (see `windows::TURN`). The functions
/// of this module take their turn themselves: do not call them from `f`.
pub fn exclusive<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(windows)]
    let _turn = crate::state::lock(&self::windows::TURN);
    f()
}

/// arboard's image support (Windows DIB, Linux). macOS uses AppKit directly.
#[cfg(not(target_os = "macos"))]
fn arboard_read_image() -> Option<ClipImage> {
    let img = arboard::Clipboard::new().ok()?.get_image().ok()?;
    let (Ok(width), Ok(height)) = (u32::try_from(img.width), u32::try_from(img.height)) else {
        return Some(ClipImage::TooLarge);
    };
    if !images::within_limits(width, height) {
        return Some(ClipImage::TooLarge);
    }
    Some(ClipImage::Rgba {
        width,
        height,
        bytes: img.bytes.into_owned(),
    })
}

#[cfg(not(any(target_os = "macos", windows)))]
fn arboard_write_image(png: &[u8]) -> Result<(), String> {
    let rgba = images::decode_for_paste(png)?;
    let (width, height) = rgba.dimensions();
    let data = arboard::ImageData {
        width: width as usize,
        height: height as usize,
        bytes: rgba.into_raw().into(),
    };
    arboard::Clipboard::new()
        .and_then(|mut cb| cb.set_image(data))
        .map_err(|e| e.to_string())
}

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
