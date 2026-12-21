//! "Restore the clipboard after pasting" (setting `restore_clipboard`, off by default).
//!
//! When the user pastes an entry from the panel, whatever was on the clipboard
//! before is snapshotted (every item and every type, in memory only), the entry
//! is written and pasted, and after `RESTORE_DELAY` the snapshot is written back,
//! but only if the clipboard still holds what we wrote (change counter unchanged).
//!
//! - Copy-only (⌘C / Ctrl+C) never restores: the user wants the entry on the clipboard.
//! - If the keystroke could not be sent, the entry stays on the clipboard ("copy only").
//! - An empty previous clipboard is not "restored" to empty: our entry stays.
//! - A snapshot larger than `MAX_SNAPSHOT_BYTES` is dropped and nothing is restored.
//! - The restore write is ours: the watcher matches it by change counter
//!   (`RestoreGuard`) and never records it. Snapshots are never stored or logged.
//!
//! This module holds the decisions (pure, tested everywhere); reading and
//! writing the clipboard is in `platform`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::commands::PasteMode;
use crate::state::lock;

/// How long after the paste keystroke the previous clipboard is written back.
/// Long enough for the target app to read the pasted entry in most cases.
pub const RESTORE_DELAY: Duration = Duration::from_millis(400);
/// Bigger previous clipboards (all types together) are not snapshotted.
pub const MAX_SNAPSHOT_BYTES: usize = 50 * 1024 * 1024;
/// How long a restore write is recognised as our own by the watcher.
const GUARD_WINDOW: Duration = Duration::from_secs(3);

/// Whether to snapshot the clipboard before writing an entry.
pub fn should_snapshot(enabled: bool, mode: PasteMode) -> bool {
    enabled && mode.pastes()
}

/// What the snapshot attempt found (content-free, for the decision).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotKind {
    Taken,
    Empty,
    TooLarge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// The paste keystroke was not sent: the entry stays as "copied".
    NotPasted,
    /// Nothing was on the clipboard before: leave our entry rather than empty it.
    WasEmpty,
    TooLarge,
    /// The clipboard changed after our write (the user or another app): keep that.
    Changed,
}

/// Decided right after the paste keystroke: whether to schedule a restore.
pub fn plan(kind: SnapshotKind, keystroke_sent: bool) -> Result<(), Skip> {
    match kind {
        _ if !keystroke_sent => Err(Skip::NotPasted),
        SnapshotKind::Empty => Err(Skip::WasEmpty),
        SnapshotKind::TooLarge => Err(Skip::TooLarge),
        SnapshotKind::Taken => Ok(()),
    }
}

/// How to tell later that the clipboard still holds what we wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Written {
    /// Change counter right after our write (macOS / Windows).
    pub count: Option<i64>,
    /// Without a counter (Linux development): hash of the text we wrote.
    pub text_hash: Option<i64>,
}

/// Decided after `RESTORE_DELAY`: restore only if nothing changed since our write.
/// `current_text_hash` is only consulted when there is no counter.
pub fn still_ours(
    written: Written,
    current_count: Option<i64>,
    current_text_hash: impl FnOnce() -> Option<i64>,
) -> Result<(), Skip> {
    let ours = match (written.count, current_count) {
        (Some(w), Some(now)) => w == now,
        (None, None) => written.text_hash.is_some() && written.text_hash == current_text_hash(),
        _ => false,
    };
    if ours {
        Ok(())
    } else {
        Err(Skip::Changed)
    }
}

/// The one restore waiting for its delay. A second paste within the delay
/// adopts the first one's snapshot (the clipboard then holds the first pasted
/// entry, not what the user had), so the original content comes back in the end.
pub struct Pending<T> {
    slot: Mutex<Option<(u64, T)>>,
    next_id: AtomicU64,
}

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Self {
            slot: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }
}

impl<T> Pending<T> {
    /// Takes the waiting restore, if any (its task will then find nothing).
    pub fn adopt(&self) -> Option<T> {
        lock(&self.slot).take().map(|(_, v)| v)
    }

    /// Parks a restore; returns the id its delayed task claims it with.
    pub fn park(&self, value: T) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        *lock(&self.slot) = Some((id, value));
        id
    }

    /// The parked restore if it is still `id`'s (not adopted by a newer paste).
    pub fn claim(&self, id: u64) -> Option<T> {
        let mut slot = lock(&self.slot);
        if slot.as_ref().is_some_and(|(i, _)| *i == id) {
            slot.take().map(|(_, v)| v)
        } else {
            None
        }
    }
}

/// Recognises the clipboard changes made by a restore, by change counter only
/// (the restored content may be anything, concealed copies included).
#[derive(Default)]
pub struct RestoreGuard {
    inner: Mutex<Option<GuardRange>>,
}

#[derive(Debug, Clone, Copy)]
struct GuardRange {
    /// Counter before the restore write: changes after it are ours...
    from: i64,
    /// ...up to this one, once the write is done (`None` while writing; a
    /// write may bump the counter more than once).
    to: Option<i64>,
    at: Instant,
}

impl RestoreGuard {
    /// Call right before writing the snapshot back.
    pub fn begin(&self, from: i64, now: Instant) {
        *lock(&self.inner) = Some(GuardRange {
            from,
            to: None,
            at: now,
        });
    }

    /// Call right after writing, with the counter as it is now.
    pub fn finish(&self, to: Option<i64>) {
        if let Some(range) = lock(&self.inner).as_mut() {
            range.to = Some(to.unwrap_or(range.from).max(range.from));
        }
    }

    /// True if the watcher's newly seen `count` comes from a restore write.
    /// Seeing the final count ends the guard.
    pub fn is_own(&self, count: i64, now: Instant) -> bool {
        let mut inner = lock(&self.inner);
        let Some(range) = *inner else {
            return false;
        };
        if now.saturating_duration_since(range.at) >= GUARD_WINDOW {
            *inner = None;
            return false;
        }
        let own = count > range.from && range.to.is_none_or(|to| count <= to);
        if own && range.to == Some(count) {
            *inner = None;
        }
        own
    }
}

/// Windows: which formats of a snapshot to keep. Formats holding GDI handles
/// (not HGLOBAL memory) cannot be copied as bytes, and private ranges belong to
/// the source app; text and bitmap variants the system synthesizes from
/// another present format are left for it to synthesize again.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_restorable(format: u32, present: &[u32]) -> bool {
    const CF_TEXT: u32 = 1;
    const CF_BITMAP: u32 = 2;
    const CF_METAFILEPICT: u32 = 3;
    const CF_OEMTEXT: u32 = 7;
    const CF_DIB: u32 = 8;
    const CF_PALETTE: u32 = 9;
    const CF_UNICODETEXT: u32 = 13;
    const CF_ENHMETAFILE: u32 = 14;
    const CF_DIBV5: u32 = 17;
    const CF_OWNERDISPLAY: u32 = 0x80;
    const CF_DSPBITMAP: u32 = 0x82;
    const CF_DSPMETAFILEPICT: u32 = 0x83;
    const CF_DSPENHMETAFILE: u32 = 0x8E;
    match format {
        0 => false,
        CF_BITMAP | CF_METAFILEPICT | CF_PALETTE | CF_ENHMETAFILE => false,
        CF_OWNERDISPLAY | CF_DSPBITMAP | CF_DSPMETAFILEPICT | CF_DSPENHMETAFILE => false,
        // CF_PRIVATEFIRST..CF_GDIOBJLAST
        0x200..=0x3FF => false,
        CF_TEXT | CF_OEMTEXT => !present.contains(&CF_UNICODETEXT),
        CF_DIB => !present.contains(&CF_DIBV5),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: Written = Written {
        count: Some(10),
        text_hash: None,
    };

    #[test]
    fn copy_mode_and_off_never_snapshot() {
        assert!(should_snapshot(true, PasteMode::Paste));
        assert!(should_snapshot(true, PasteMode::Plain));
        assert!(!should_snapshot(true, PasteMode::Copy));
        assert!(!should_snapshot(false, PasteMode::Paste));
        assert!(!should_snapshot(false, PasteMode::Copy));
    }

    #[test]
    fn plan_skips_empty_oversized_and_unpasted() {
        assert_eq!(plan(SnapshotKind::Taken, true), Ok(()));
        assert_eq!(plan(SnapshotKind::Empty, true), Err(Skip::WasEmpty));
        assert_eq!(plan(SnapshotKind::TooLarge, true), Err(Skip::TooLarge));
        assert_eq!(plan(SnapshotKind::Taken, false), Err(Skip::NotPasted));
    }

    #[test]
    fn restores_only_while_the_counter_is_unchanged() {
        let no_text = || panic!("not read when a counter exists");
        assert_eq!(still_ours(W, Some(10), no_text), Ok(()));
        assert_eq!(still_ours(W, Some(11), no_text), Err(Skip::Changed));
        assert_eq!(still_ours(W, None, no_text), Err(Skip::Changed));
    }

    #[test]
    fn without_a_counter_the_text_is_compared() {
        let w = Written {
            count: None,
            text_hash: Some(7),
        };
        assert_eq!(still_ours(w, None, || Some(7)), Ok(()));
        assert_eq!(still_ours(w, None, || Some(8)), Err(Skip::Changed));
        assert_eq!(still_ours(w, None, || None), Err(Skip::Changed));
        let unknown = Written {
            count: None,
            text_hash: None,
        };
        assert_eq!(still_ours(unknown, None, || None), Err(Skip::Changed));
    }

    #[test]
    fn a_second_paste_adopts_the_waiting_snapshot() {
        let p = Pending::<&str>::default();
        let first = p.park("original");
        // Second paste before the first restore ran: takes the original over.
        let adopted = p.adopt();
        assert_eq!(adopted, Some("original"));
        let second = p.park(adopted.unwrap());
        assert_eq!(p.claim(first), None);
        assert_eq!(p.claim(second), Some("original"));
        assert_eq!(p.claim(second), None);
        assert_eq!(p.adopt(), None);
    }

    #[test]
    fn guard_suppresses_only_the_restore_write() {
        let g = RestoreGuard::default();
        let t = Instant::now();
        assert!(!g.is_own(5, t));
        g.begin(10, t);
        // Mid-write (counter may move more than once): ours.
        assert!(g.is_own(11, t));
        g.finish(Some(12));
        assert!(!g.is_own(10, t));
        assert!(g.is_own(12, t));
        // Seen the final count: guard is over; later copies are recorded.
        assert!(!g.is_own(13, t));
    }

    #[test]
    fn guard_does_not_cover_later_copies_or_expire_late() {
        let g = RestoreGuard::default();
        let t = Instant::now();
        g.begin(10, t);
        g.finish(Some(11));
        // The user copied again before the watcher polled: not ours.
        assert!(!g.is_own(12, t));
        assert!(g.is_own(11, t));

        g.begin(20, t);
        g.finish(Some(21));
        assert!(!g.is_own(21, t + GUARD_WINDOW));
        assert!(!g.is_own(21, t));
    }

    /// Needs an X display: `xvfb-run cargo test -- --ignored restore_roundtrip`.
    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    #[ignore]
    fn restore_roundtrip_on_x11() {
        use crate::platform::{self, Snapshotted};
        let mut cb = arboard::Clipboard::new().unwrap();
        cb.set_text("previous A").unwrap();
        let Snapshotted::Taken(snapshot) = platform::snapshot(MAX_SNAPSHOT_BYTES).unwrap() else {
            panic!("expected a snapshot");
        };
        assert!(matches!(
            platform::snapshot(4).unwrap(),
            Snapshotted::TooLarge
        ));
        cb.set_text("pasted B").unwrap();
        assert_eq!(cb.get_text().unwrap(), "pasted B");
        platform::restore(&snapshot).unwrap();
        assert_eq!(cb.get_text().unwrap(), "previous A");
    }

    #[test]
    fn windows_formats() {
        let text = [13, 1, 7, 16];
        assert!(windows_restorable(13, &text));
        assert!(!windows_restorable(1, &text));
        assert!(!windows_restorable(7, &text));
        assert!(windows_restorable(16, &text));
        assert!(windows_restorable(1, &[1]));
        let image = [17, 8, 2];
        assert!(windows_restorable(17, &image));
        assert!(!windows_restorable(8, &image));
        assert!(!windows_restorable(2, &image));
        assert!(windows_restorable(8, &[8, 2]));
        for gdi in [3, 9, 14, 0x80, 0x82, 0x83, 0x8E, 0x200, 0x2FF, 0x300, 0x3FF] {
            assert!(!windows_restorable(gdi, &[]), "{gdi:#x}");
        }
        // HDROP, registered formats (HTML Format, exclusion markers…).
        assert!(windows_restorable(15, &[]));
        assert!(windows_restorable(0xC0F3, &[]));
    }
}
