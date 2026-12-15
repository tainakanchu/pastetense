//! Background thread polling a cheap clipboard change counter.

use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter, Manager};

use rusqlite::Connection;

use crate::db::{self, Hole, HoleReason, Saved};
use crate::platform;
use crate::state::AppState;
use crate::sync;

const POLL_INTERVAL: Duration = Duration::from_millis(400);
pub const HISTORY_CHANGED: &str = "history-changed";
pub const HOLE_ADDED: &str = "hole-added";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn spawn(app: AppHandle) {
    let result = thread::Builder::new()
        .name("clipboard-watcher".into())
        .spawn(move || run(app));
    if let Err(e) = result {
        eprintln!("clipkeep: failed to start clipboard watcher: {e}");
    }
}

fn run(app: AppHandle) {
    let mut clipboard: Option<arboard::Clipboard> = None;
    let mut last_count = platform::change_count();
    // Only used when no change counter exists (Linux dev fallback). Seeded with the
    // current clipboard so startup does not capture it (same as with a counter).
    let mut last_hash: Option<i64> = None;
    if last_count.is_none() {
        clipboard = arboard::Clipboard::new().ok();
        last_hash = clipboard
            .as_mut()
            .and_then(|cb| cb.get_text().ok())
            .map(|t| db::hash_text(&t));
    }
    let mut gate = HoleGate::default();

    loop {
        thread::sleep(POLL_INTERVAL);
        let state = app.state::<AppState>();

        let count = platform::change_count();
        let has_counter = count.is_some();
        if has_counter {
            if count == last_count {
                continue;
            }
            last_count = count;
        }
        // While paused we still follow the counter so resuming doesn't capture stale
        // content. Paused copies are not holes either: nothing is recorded at all.
        if state.is_paused() {
            continue;
        }

        let max_items = state.max_items.load(Ordering::Relaxed);
        let outcome = if platform::is_sensitive() {
            // Never read the content of a concealed copy.
            let conn = state.db();
            ingest(&conn, &mut gate, Observed::Concealed, max_items, now_ms())
        } else {
            if clipboard.is_none() {
                clipboard = arboard::Clipboard::new().ok();
            }
            let Some(cb) = clipboard.as_mut() else {
                continue;
            };
            // Non-text content (images, files) simply yields an error here.
            let Ok(text) = cb.get_text() else {
                continue;
            };
            let hash = db::hash_text(&text);
            if !has_counter {
                if last_hash == Some(hash) {
                    continue;
                }
                last_hash = Some(hash);
            }
            if state.take_self_write(hash) {
                continue;
            }
            let conn = state.db();
            let r = ingest(
                &conn,
                &mut gate,
                Observed::Text { text: &text, hash },
                max_items,
                now_ms(),
            );
            drop(conn);
            drop(text);
            r
        };

        match outcome {
            Ok(Outcome::Ignored) => {}
            Ok(Outcome::Hole(hole)) => {
                let _ = app.emit(HOLE_ADDED, hole);
            }
            Ok(Outcome::Saved { queued }) => {
                if queued {
                    state.sync.poke();
                }
                let _ = app.emit(HISTORY_CHANGED, ());
            }
            Err(e) => eprintln!("clipkeep: failed to store clipboard item: {e}"),
        }
    }
}

/// What the watcher saw on a clipboard change.
pub(crate) enum Observed<'a> {
    /// The source app asked not to record this copy; the content is never read.
    Concealed,
    Text {
        text: &'a str,
        hash: i64,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Ignored,
    Hole(Hole),
    Saved { queued: bool },
}

/// Why `text` would not be recorded, if at all.
pub(crate) fn skip_reason(text: &str) -> Option<HoleReason> {
    if text.len() > db::MAX_TEXT_BYTES {
        Some(HoleReason::TooLarge)
    } else if text.trim().is_empty() {
        Some(HoleReason::Blank)
    } else {
        None
    }
}

/// Collapses repeated notifications for the same skipped copy into one hole.
/// In memory only: the hash of a skipped text never reaches the database.
#[derive(Default)]
pub(crate) struct HoleGate {
    last: Option<(HoleReason, Option<i64>, i64)>,
}

/// Concealed copies cannot be compared by content; password managers often
/// write the pasteboard several times per copy, so merge those within this window.
const CONCEALED_MERGE_MS: i64 = 1500;

impl HoleGate {
    fn admit(&mut self, reason: HoleReason, hash: Option<i64>, now: i64) -> bool {
        let dup = match self.last {
            Some((r, h, at)) if r == reason => match (h, hash) {
                (Some(a), Some(b)) => a == b,
                _ => now - at < CONCEALED_MERGE_MS,
            },
            _ => false,
        };
        self.last = Some((reason, hash, now));
        !dup
    }

    fn reset(&mut self) {
        self.last = None;
    }
}

/// Store one observed clipboard change: as an item, as a hole, or not at all.
/// Holes are local only: they never produce sync ops.
pub(crate) fn ingest(
    conn: &Connection,
    gate: &mut HoleGate,
    observed: Observed<'_>,
    max_items: u32,
    now: i64,
) -> rusqlite::Result<Outcome> {
    let (reason, hash) = match observed {
        Observed::Concealed => (HoleReason::Concealed, None),
        Observed::Text { text, hash } => match skip_reason(text) {
            Some(reason) => (reason, Some(hash)),
            None => {
                gate.reset();
                let saved = db::save(conn, text, now)?;
                // Sync bookkeeping must never block capturing.
                let queued = match sync::store::record_add(conn, text, now) {
                    Ok(q) => q,
                    Err(e) => {
                        eprintln!("clipkeep: sync: {e}");
                        false
                    }
                };
                if matches!(saved, Saved::Inserted(_)) {
                    // Pruning is local-only: it never emits Delete ops.
                    db::prune(conn, max_items)?;
                }
                return Ok(Outcome::Saved { queued });
            }
        },
    };
    if !gate.admit(reason, hash, now) {
        return Ok(Outcome::Ignored);
    }
    let hole = db::record_hole(conn, reason, now)?;
    db::prune_holes(conn, max_items)?;
    Ok(Outcome::Hole(hole))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> Observed<'_> {
        Observed::Text {
            text: t,
            hash: db::hash_text(t),
        }
    }

    fn hole_reasons(c: &Connection) -> Vec<String> {
        c.prepare("SELECT reason FROM skipped_events ORDER BY at")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn records_a_hole_per_reason() {
        let c = db::open_in_memory().unwrap();
        sync::store::set_emitting(&c, true).unwrap();
        let mut g = HoleGate::default();
        let big = "x".repeat(db::MAX_TEXT_BYTES + 1);
        assert!(matches!(
            ingest(&c, &mut g, Observed::Concealed, 100, 1).unwrap(),
            Outcome::Hole(Hole {
                reason: HoleReason::Concealed,
                ..
            })
        ));
        assert!(matches!(
            ingest(&c, &mut g, text(&big), 100, 2).unwrap(),
            Outcome::Hole(Hole {
                reason: HoleReason::TooLarge,
                ..
            })
        ));
        assert!(matches!(
            ingest(&c, &mut g, text(" \n\t "), 100, 3).unwrap(),
            Outcome::Hole(Hole {
                reason: HoleReason::Blank,
                ..
            })
        ));
        assert_eq!(hole_reasons(&c), ["concealed", "too_large", "blank"]);
        // Nothing about the skipped content was stored anywhere.
        let items: i64 = c
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(items, 0);
        // Holes are local only: no sync ops, even with sync emitting.
        let ops: i64 = c
            .query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ops, 0);
        ingest(&c, &mut g, text("real"), 100, 4).unwrap();
        let ops: i64 = c
            .query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ops, 1, "sanity: a real copy is queued");
    }

    #[test]
    fn duplicates_do_not_punch_twice() {
        let c = db::open_in_memory().unwrap();
        let mut g = HoleGate::default();
        assert!(matches!(
            ingest(&c, &mut g, text("  "), 100, 1).unwrap(),
            Outcome::Hole(_)
        ));
        assert_eq!(
            ingest(&c, &mut g, text("  "), 100, 5_000).unwrap(),
            Outcome::Ignored
        );
        // Concealed bursts collapse; a later concealed copy is a new hole.
        assert!(matches!(
            ingest(&c, &mut g, Observed::Concealed, 100, 6_000).unwrap(),
            Outcome::Hole(_)
        ));
        assert_eq!(
            ingest(&c, &mut g, Observed::Concealed, 100, 6_300).unwrap(),
            Outcome::Ignored
        );
        assert!(matches!(
            ingest(&c, &mut g, Observed::Concealed, 100, 9_000).unwrap(),
            Outcome::Hole(_)
        ));
        // A real copy in between resets the gate.
        assert!(matches!(
            ingest(&c, &mut g, text("hi"), 100, 10_000).unwrap(),
            Outcome::Saved { .. }
        ));
        assert!(matches!(
            ingest(&c, &mut g, text("  "), 100, 11_000).unwrap(),
            Outcome::Hole(_)
        ));
        assert_eq!(hole_reasons(&c).len(), 4);
    }

    #[test]
    fn normal_text_is_saved_not_a_hole() {
        let c = db::open_in_memory().unwrap();
        let mut g = HoleGate::default();
        assert!(matches!(
            ingest(&c, &mut g, text(" padded "), 100, 1).unwrap(),
            Outcome::Saved { .. }
        ));
        assert!(hole_reasons(&c).is_empty());
        assert_eq!(skip_reason("a"), None);
        assert_eq!(
            skip_reason("\u{3000}"),
            Some(HoleReason::Blank),
            "ideographic space"
        );
    }
}
