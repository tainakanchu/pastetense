//! Background thread polling a cheap clipboard change counter.

use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter, Manager};

use rusqlite::Connection;
use zeroize::Zeroizing;

use crate::db::{self, Hole, HoleReason, Saved};
use crate::hold::{Held, SecretHold};
use crate::platform::{self, Marker};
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
        eprintln!("pastetense: failed to start clipboard watcher: {e}");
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

        // Held secrets run out on their own; the panel drops the plug on refresh.
        if state.held.expire(now_ms()) {
            let _ = app.emit(HISTORY_CHANGED, ());
        }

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
        let marker = platform::clipboard_marker();
        if marker != Marker::None && state.is_concealed_self_write() {
            // Our own paste of a held secret: not a new copy.
            continue;
        }
        let hold_ttl = state.hold_ttl_ms().filter(|_| marker == Marker::Holdable);
        let outcome = if let Some(ttl) = hold_ttl {
            // Holdable concealed copy and the user opted in: read it into wiped
            // memory only. It is never stored, logged or emitted.
            if clipboard.is_none() {
                clipboard = arboard::Clipboard::new().ok();
            }
            let secret = clipboard
                .as_mut()
                .and_then(|cb| cb.get_text().ok())
                .map(Zeroizing::new);
            let conn = state.db();
            capture_concealed(
                &conn,
                &mut gate,
                &state.held,
                secret,
                ttl,
                max_items,
                now_ms(),
            )
        } else if marker != Marker::None {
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
            Ok(Outcome::Plugged) => {
                let _ = app.emit(HISTORY_CHANGED, ());
            }
            Ok(Outcome::Hole(hole)) => {
                let _ = app.emit(HOLE_ADDED, hole);
            }
            Ok(Outcome::Saved { queued }) => {
                if queued {
                    state.sync.poke();
                }
                let _ = app.emit(HISTORY_CHANGED, ());
            }
            Err(e) => eprintln!("pastetense: failed to store clipboard item: {e}"),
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
    /// A repeat of the last concealed copy started holding its secret.
    Plugged,
    Saved {
        queued: bool,
    },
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
    /// Id of the last hole recorded, so a burst can attach its secret to it.
    last_hole: Option<String>,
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
        self.last_hole = None;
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
                        eprintln!("pastetense: sync: {e}");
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
    gate.last_hole = Some(hole.id.clone());
    db::prune_holes(conn, max_items)?;
    Ok(Outcome::Hole(hole))
}

/// A holdable concealed copy while secret hold is on: recorded as an ordinary
/// hole (time + reason), and `secret` is held in memory for that hole only.
/// Repeated writes of the same copy (merged by the gate) update the held text
/// but never extend its time.
pub(crate) fn capture_concealed(
    conn: &Connection,
    gate: &mut HoleGate,
    held: &SecretHold,
    secret: Option<Zeroizing<String>>,
    ttl_ms: i64,
    max_items: u32,
    now: i64,
) -> rusqlite::Result<Outcome> {
    let mut outcome = ingest(conn, gate, Observed::Concealed, max_items, now)?;
    let Some(secret) = secret else {
        return Ok(outcome);
    };
    match &mut outcome {
        Outcome::Hole(hole) => {
            if let Held::New(until) = held.hold(&hole.id, secret, now, ttl_ms) {
                hole.held_until = Some(until);
            }
        }
        Outcome::Ignored => {
            if let Some(id) = gate.last_hole.as_deref() {
                if matches!(held.hold(id, secret, now, ttl_ms), Held::New(_)) {
                    outcome = Outcome::Plugged;
                }
            }
        }
        Outcome::Plugged | Outcome::Saved { .. } => {}
    }
    Ok(outcome)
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

    const SECRET: &str = "pw-7Qx!correct-horse-battery-staple";

    fn secret() -> Option<Zeroizing<String>> {
        Some(Zeroizing::new(SECRET.to_owned()))
    }

    #[test]
    fn concealed_copy_is_a_hole_with_a_held_secret() {
        let c = db::open_in_memory().unwrap();
        let held = SecretHold::default();
        let mut g = HoleGate::default();
        let Outcome::Hole(hole) =
            capture_concealed(&c, &mut g, &held, secret(), 120_000, 100, 1_000).unwrap()
        else {
            panic!("expected a hole");
        };
        assert_eq!(hole.reason, HoleReason::Concealed);
        assert_eq!(hole.held_until, Some(121_000));
        assert_eq!(held.secret(&hole.id, 1_000).unwrap().as_str(), SECRET);

        // The password manager writes again within the burst window: same hole,
        // content replaced, time not extended.
        let again = Some(Zeroizing::new("pw-2".to_owned()));
        assert_eq!(
            capture_concealed(&c, &mut g, &held, again, 120_000, 100, 1_400).unwrap(),
            Outcome::Ignored
        );
        assert_eq!(held.secret(&hole.id, 1_400).unwrap().as_str(), "pw-2");
        assert_eq!(held.held_until(&hole.id, 1_400), Some(121_000));
        assert_eq!(hole_reasons(&c), ["concealed"]);

        // Unreadable content: still an ordinary hole, nothing held.
        let Outcome::Hole(h2) =
            capture_concealed(&c, &mut g, &held, None, 120_000, 100, 9_000).unwrap()
        else {
            panic!("expected a hole");
        };
        assert_eq!(h2.held_until, None);
    }

    #[test]
    fn a_burst_that_only_then_carries_text_plugs_the_existing_hole() {
        let c = db::open_in_memory().unwrap();
        let held = SecretHold::default();
        let mut g = HoleGate::default();
        let blank = Some(Zeroizing::new(String::new()));
        let Outcome::Hole(hole) =
            capture_concealed(&c, &mut g, &held, blank, 60_000, 100, 0).unwrap()
        else {
            panic!("expected a hole");
        };
        assert_eq!(hole.held_until, None);
        assert_eq!(
            capture_concealed(&c, &mut g, &held, secret(), 60_000, 100, 300).unwrap(),
            Outcome::Plugged
        );
        assert_eq!(held.held_until(&hole.id, 300), Some(60_300));
    }

    /// The held secret must never reach the database file, its WAL, the sync
    /// outbox or the list payload sent to the UI.
    #[test]
    fn held_secret_never_reaches_disk_or_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite3");
        let held = SecretHold::default();
        {
            let c = db::open(&path).unwrap();
            sync::store::set_emitting(&c, true).unwrap();
            let mut g = HoleGate::default();
            let out = capture_concealed(&c, &mut g, &held, secret(), 120_000, 100, 1_000).unwrap();
            assert!(matches!(out, Outcome::Hole(_)));
            // Ordinary copies around it go through sync as usual.
            ingest(&c, &mut g, text("before and after"), 100, 2_000).unwrap();
            capture_concealed(&c, &mut g, &held, secret(), 120_000, 100, 5_000).unwrap();

            let mut entries = db::list_entries(&c, "", 100).unwrap();
            held.annotate(&mut entries, 6_000);
            let payload = serde_json::to_string(&entries).unwrap();
            assert!(payload.contains("heldUntil"), "{payload}");
            assert!(!payload.contains(SECRET), "{payload}");

            let outbox: i64 = c
                .query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))
                .unwrap();
            assert_eq!(outbox, 1, "only the ordinary copy is queued");
            scan_dir(dir.path());
        }
        // Closed (WAL checkpointed into the main file): scan again.
        scan_dir(dir.path());
        assert!(!held.is_empty(), "sanity: the secret was held all along");
    }

    /// Scans every file of the database (main, WAL, SHM) for the secret.
    /// Positive control: the ordinary copy is found, so the scan sees stored text.
    fn scan_dir(dir: &std::path::Path) {
        let contains = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
        let mut saw_plain = false;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            assert!(
                !contains(&bytes, SECRET.as_bytes()),
                "secret found in {}",
                path.display()
            );
            saw_plain |= contains(&bytes, b"before and after");
        }
        assert!(saw_plain, "control text not found: the scan is blind");
    }
}
