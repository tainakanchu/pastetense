//! Background thread polling a cheap clipboard change counter.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter, Manager};

use rusqlite::Connection;
use zeroize::Zeroizing;

use crate::apps::{App, AppFilter};
use crate::db::{self, Hole, HoleReason, NewImage, Saved};
use crate::formats::Formats;
use crate::hold::{Held, SecretHold};
use crate::images::{self, ImageStore};
use crate::pause;
use crate::platform::{self, Marker, MarkerChanged};
use crate::state::{lock, AppState};
use crate::sync;

const POLL_INTERVAL: Duration = Duration::from_millis(400);
/// From noticing a change to looking at it. An app writes its copy in steps, a
/// "do not record" marker often last, and only Windows tells when it is done.
const SETTLE: Duration = Duration::from_millis(50);
pub const HISTORY_CHANGED: &str = "history-changed";
pub const HOLE_ADDED: &str = "hole-added";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn spawn(app: AppHandle) {
    let gate = Arc::new(Mutex::new(HoleGate::default()));
    let images = ImageWorker::spawn(app.clone(), gate.clone());
    let result = thread::Builder::new()
        .name("clipboard-watcher".into())
        .spawn(move || run(app, gate, images));
    if let Err(e) = result {
        eprintln!("pastetense: failed to start clipboard watcher: {e}");
    }
}

fn run(app: AppHandle, gate: Arc<Mutex<HoleGate>>, images: Option<ImageWorker>) {
    let mut clip = OsClip::default();
    let mut last_count = platform::change_count();
    // Only used when no change counter exists (Linux dev fallback). Seeded with the
    // current clipboard so startup does not capture it (same as with a counter).
    let mut last_hash: Option<i64> = None;
    if last_count.is_none() {
        let text = clip.read_text(Marker::None).ok().flatten();
        last_hash = text.map(|t| db::hash_text(&t));
    }

    let mut pause_minutes = None;
    loop {
        thread::sleep(POLL_INTERVAL);
        let state = app.state::<AppState>();

        // Held secrets run out on their own; the panel drops the plug on refresh.
        if state.held.expire(now_ms()) {
            let _ = app.emit(HISTORY_CHANGED, ());
        }

        let mut count = platform::change_count();
        // A timed pause ends by itself, too. What was copied until now stays unrecorded.
        if pause::tick(&app, &mut pause_minutes) {
            last_count = count;
        }
        let has_counter = count.is_some();
        if has_counter {
            if count == last_count {
                continue;
            }
            thread::sleep(SETTLE);
            count = platform::change_count();
            last_count = count;
            // Our own restore of the previous clipboard (any content, markers included).
            if count.is_some_and(|c| state.restore_guard.is_own(c, Instant::now())) {
                continue;
            }
        }
        // While paused we still follow the counter so resuming doesn't capture stale
        // content. Paused copies are not holes either: nothing is recorded at all.
        if state.is_paused() {
            continue;
        }

        let max_items = state.max_items.load(Ordering::Relaxed);
        let own = OwnWrites {
            any: state.has_recent_self_write(),
            concealed: state.is_concealed_self_write(),
        };
        let seen = look(&mut clip, &state.apps, state.hold_ttl_ms().is_some(), own);
        let outcome = match seen {
            Look::Own => {
                state.clear_self_writes();
                continue;
            }
            Look::OwnConcealed => continue,
            Look::Excluded => {
                let conn = state.db();
                ingest(
                    &conn,
                    &mut lock(&gate),
                    Observed::Excluded,
                    max_items,
                    now_ms(),
                )
            }
            Look::Hold(secret) => {
                let ttl = state.hold_ttl_ms().unwrap_or(0);
                let conn = state.db();
                capture_concealed(
                    &conn,
                    &mut lock(&gate),
                    &state.held,
                    secret,
                    ttl,
                    max_items,
                    now_ms(),
                )
            }
            Look::Concealed => {
                // Never read the content of a concealed copy (images included).
                let conn = state.db();
                ingest(
                    &conn,
                    &mut lock(&gate),
                    Observed::Concealed,
                    max_items,
                    now_ms(),
                )
            }
            // Non-text content (images, files) simply has no text here.
            Look::Plain(text) => {
                // Text wins when both are present (Office cells, Finder files: the
                // text is what people paste). Image-only, or only blank text: image.
                let has_text = text.as_deref().is_some_and(|t| !t.trim().is_empty());
                if !has_text && state.record_images.load(Ordering::Relaxed) && platform::has_image()
                {
                    if let Some(worker) = &images {
                        let blank_hash = text.as_deref().map(db::hash_text);
                        worker.offer(count, blank_hash);
                        continue;
                    }
                }
                let Some(text) = text else {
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
                let mut formats = formats_for(&mut clip, &text);
                // The clipboard changed while reading: keep the text, not
                // formatting that may belong to the next copy.
                if has_counter && platform::change_count() != count {
                    formats = Formats::default();
                }
                let conn = state.db();
                let r = ingest(
                    &conn,
                    &mut lock(&gate),
                    Observed::Text {
                        text: &text,
                        hash,
                        formats: &formats,
                    },
                    max_items,
                    now_ms(),
                );
                drop(conn);
                drop(text);
                r
            }
        };
        report(&app, &state, outcome.map_err(|e| e.to_string()));
    }
}

/// The clipboard as the watcher reads it, one step at a time, so that each
/// decision reads no more than it needs (tests use a fake).
pub(crate) trait ClipSource {
    /// The app the copy came from (cheap; no content).
    fn source_app(&mut self) -> Option<App>;
    /// "Do not record" markers (type list only; no content).
    fn marker(&mut self) -> Marker;
    /// The text of a copy whose marker is `marker`. An app may set its marker
    /// after the text, so this checks that it still is.
    fn read_text(&mut self, marker: Marker) -> Result<Option<String>, MarkerChanged>;
    /// HTML / RTF next to the text (each within `formats::MAX_FORMAT_BYTES`).
    fn read_formats(&mut self) -> Formats;
}

/// The real clipboard.
#[derive(Default)]
struct OsClip {
    /// Opened lazily and kept.
    #[cfg(not(windows))]
    clipboard: Option<arboard::Clipboard>,
}

impl ClipSource for OsClip {
    fn source_app(&mut self) -> Option<App> {
        platform::source_app()
    }

    fn marker(&mut self) -> Marker {
        platform::clipboard_marker()
    }

    #[cfg(windows)]
    fn read_text(&mut self, marker: Marker) -> Result<Option<String>, MarkerChanged> {
        platform::read_text(marker)
    }

    #[cfg(not(windows))]
    fn read_text(&mut self, marker: Marker) -> Result<Option<String>, MarkerChanged> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        let text = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok());
        let mut text = text.map(Zeroizing::new);
        // Nothing keeps the app from writing meanwhile: check afterwards.
        if platform::clipboard_marker() != marker {
            return Err(MarkerChanged);
        }
        Ok(text.as_mut().map(|t| std::mem::take(&mut **t)))
    }

    fn read_formats(&mut self) -> Formats {
        platform::read_formats()
    }
}

/// The formatting of a text copy that will be stored. Not read at all for a
/// text that becomes a hole (too large, blank).
pub(crate) fn formats_for(src: &mut impl ClipSource, text: &str) -> Formats {
    if skip_reason(text).is_some() {
        return Formats::default();
    }
    src.read_formats()
}

/// Recent writes of our own (paste from history, held secret, restore).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct OwnWrites {
    /// Any of our writes is recent (text, image or held secret).
    pub any: bool,
    /// A held secret was just written (marked, so not comparable by content).
    pub concealed: bool,
}

/// What a clipboard change is, found by reading as little as possible.
#[derive(Debug)]
pub(crate) enum Look {
    /// Copied in an excluded app: nothing about the content was read.
    Excluded,
    /// Most likely our own paste into an excluded app: skipped, nothing read.
    Own,
    /// Our own paste of a held secret.
    OwnConcealed,
    /// A plain password copy while secret hold is on: read into wiped memory only.
    Hold(Option<Zeroizing<String>>),
    /// Marked "do not record": never read.
    Concealed,
    /// A normal copy and its text, if any.
    Plain(Option<String>),
}

/// Classifies a clipboard change and reads its text if it may be read. The
/// source app is noted for the "add an excluded app" picker (memory only). An
/// excluded app wins over everything else, secret hold included: its copy is
/// never read.
pub(crate) fn look(
    src: &mut impl ClipSource,
    apps: &AppFilter,
    hold: bool,
    own: OwnWrites,
) -> Look {
    // Again if the marker changed before the text was read: the app was still
    // writing. No marker, then holdable, then not holdable is as far as it goes.
    for _ in 0..3 {
        if let Some(app) = src.source_app() {
            apps.note(&app);
            if apps.is_excluded(&app) {
                // macOS reports the frontmost app, which is the paste target when
                // we write ourselves: do not turn our own paste into a hole.
                return if own.any { Look::Own } else { Look::Excluded };
            }
        }
        let marker = src.marker();
        if marker != Marker::None && own.concealed {
            return Look::OwnConcealed;
        }
        match marker {
            Marker::None => {
                if let Ok(text) = src.read_text(marker) {
                    return Look::Plain(text);
                }
            }
            Marker::Holdable if hold => {
                if let Ok(text) = src.read_text(marker) {
                    return Look::Hold(text.map(Zeroizing::new));
                }
            }
            _ => return Look::Concealed,
        }
    }
    Look::Concealed
}

/// Tells the panel (and sync) what happened.
fn report(app: &AppHandle, state: &AppState, outcome: Result<Outcome, String>) {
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
            // Pruning may have dropped image rows: remove their files.
            if let Err(e) = state.images.sweep(&state.db()) {
                eprintln!("pastetense: images: {e}");
            }
            let _ = app.emit(HISTORY_CHANGED, ());
        }
        Err(e) => eprintln!("pastetense: failed to store clipboard item: {e}"),
    }
}

/// A clipboard change that may be an image, for the image worker.
struct ImageJob {
    /// Change count it was seen at (`None` without a counter).
    count: Option<i64>,
    /// The clipboard also had blank text: a `blank` hole if there is no image after all.
    blank_hash: Option<i64>,
}

/// Reading, decoding, hashing and encoding images happens on this thread so
/// the watcher's 400 ms poll never waits for it. One image is in memory at a time.
struct ImageWorker {
    tx: mpsc::Sender<ImageJob>,
    /// Without a change counter the watcher offers every poll: only one at a time.
    busy: Arc<AtomicBool>,
}

impl ImageWorker {
    fn spawn(app: AppHandle, gate: Arc<Mutex<HoleGate>>) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<ImageJob>();
        let busy = Arc::new(AtomicBool::new(false));
        let worker_busy = busy.clone();
        let spawned = thread::Builder::new()
            .name("image-worker".into())
            .spawn(move || {
                let mut last_key = None;
                if platform::change_count().is_none() {
                    // Like the text seed: what is on the clipboard at startup is not new.
                    last_key = platform::read_image().and_then(|c| match images::prepare(c) {
                        images::Prepared::Image(d) => Some(d.key),
                        _ => None,
                    });
                }
                while let Ok(job) = rx.recv() {
                    let state = app.state::<AppState>();
                    let outcome = image_job(&state, &gate, job, &mut last_key);
                    worker_busy.store(false, Ordering::Release);
                    report(&app, &state, outcome);
                }
            });
        match spawned {
            Ok(_) => Some(Self { tx, busy }),
            Err(e) => {
                eprintln!("pastetense: failed to start image worker: {e}");
                None
            }
        }
    }

    fn offer(&self, count: Option<i64>, blank_hash: Option<i64>) {
        if count.is_none() && self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.tx.send(ImageJob { count, blank_hash });
    }
}

fn image_job(
    state: &AppState,
    gate: &Mutex<HoleGate>,
    job: ImageJob,
    last_key: &mut Option<String>,
) -> Result<Outcome, String> {
    let current = || job.count.is_none() || platform::change_count() == job.count;
    // Stale (a newer change is queued behind us), paused or turned off meanwhile.
    if !current() || state.is_paused() || !state.record_images.load(Ordering::Relaxed) {
        return Ok(Outcome::Ignored);
    }
    // Markers were checked by the watcher; check again in case the content changed.
    if platform::clipboard_marker() != Marker::None {
        return Ok(Outcome::Ignored);
    }
    let clip = platform::read_image();
    if !current() {
        return Ok(Outcome::Ignored);
    }
    let max_items = state.max_items.load(Ordering::Relaxed);
    let Some(clip) = clip else {
        return match job.blank_hash {
            Some(hash) => ingest(
                &state.db(),
                &mut lock(gate),
                Observed::Skipped(HoleReason::Blank, Some(hash)),
                max_items,
                now_ms(),
            )
            .map_err(|e| e.to_string()),
            None => Ok(Outcome::Ignored),
        };
    };
    let decoded = match images::prepare(clip) {
        images::Prepared::Image(d) => d,
        images::Prepared::TooLarge => {
            return ingest(
                &state.db(),
                &mut lock(gate),
                Observed::Skipped(HoleReason::TooLarge, None),
                max_items,
                now_ms(),
            )
            .map_err(|e| e.to_string());
        }
        images::Prepared::Unreadable => return Ok(Outcome::Ignored),
    };
    if job.count.is_none() {
        if last_key.as_deref() == Some(decoded.key.as_str()) {
            return Ok(Outcome::Ignored);
        }
        *last_key = Some(decoded.key.clone());
    }
    if state.take_image_self_write() {
        return Ok(Outcome::Ignored);
    }
    store_image(
        state.db_mutex(),
        &state.images,
        gate,
        decoded,
        max_items,
        now_ms(),
    )
}

/// Bump an image already in history, or encode it, write its files and insert
/// it. Encoding happens without the database lock; the files are written under
/// it so a concurrent `sweep` cannot remove them before the row exists.
/// With image sync on, an `AddImage` op is queued (and its blob for upload).
pub(crate) fn store_image(
    db: &Mutex<Connection>,
    store: &ImageStore,
    gate: &Mutex<HoleGate>,
    decoded: images::Decoded,
    max_items: u32,
    now: i64,
) -> Result<Outcome, String> {
    let err = |e: rusqlite::Error| e.to_string();
    if db::bump_image(&lock(db), decoded.hash, now)
        .map_err(err)?
        .is_some()
    {
        lock(gate).reset();
        let queued = record_image(&lock(db), &decoded.key, now);
        return Ok(Outcome::Saved { queued });
    }
    let (key, hash) = (decoded.key.clone(), decoded.hash);
    let enc = images::encode(decoded).map_err(|e| e.to_string())?;
    let conn = lock(db);
    store.write(&key, &enc).map_err(|e| e.to_string())?;
    let saved = db::save_image(
        &conn,
        &NewImage {
            key: &key,
            hash,
            width: enc.width,
            height: enc.height,
            bytes: enc.png.len() as i64,
        },
        now,
    )
    .map_err(err)?;
    if matches!(saved, Saved::Inserted(_)) {
        db::prune(&conn, max_items).map_err(err)?;
    }
    let queued = record_image(&conn, &key, now);
    lock(gate).reset();
    Ok(Outcome::Saved { queued })
}

/// Sync bookkeeping must never block capturing.
fn record_image(conn: &Connection, key: &str, now: i64) -> bool {
    sync::store::record_add_image(conn, key, now).unwrap_or_else(|e| {
        eprintln!("pastetense: sync: {e}");
        false
    })
}

/// What the watcher saw on a clipboard change.
pub(crate) enum Observed<'a> {
    /// The source app asked not to record this copy; the content is never read.
    Concealed,
    /// Copied in an excluded app; the content is never read.
    Excluded,
    Text {
        text: &'a str,
        hash: i64,
        /// HTML / RTF of the copy (empty for plain text).
        formats: &'a Formats,
    },
    /// Not recorded for a reason found without storing anything (image over the
    /// limits; blank text next to a missing image). `hash` merges repeats.
    Skipped(HoleReason, Option<i64>),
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

    pub(crate) fn reset(&mut self) {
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
        Observed::Excluded => (HoleReason::Excluded, None),
        Observed::Skipped(reason, hash) => (reason, hash),
        Observed::Text {
            text,
            hash,
            formats,
        } => match skip_reason(text) {
            Some(reason) => (reason, Some(hash)),
            None => {
                gate.reset();
                let saved = db::save_rich(conn, text, formats, now)?;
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

    const PLAIN: &Formats = &Formats {
        html: None,
        rtf: None,
    };

    fn text(t: &str) -> Observed<'_> {
        Observed::Text {
            text: t,
            hash: db::hash_text(t),
            formats: PLAIN,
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

    // ------------------------------------------------------------ excluded apps

    /// A clipboard that counts what was read.
    struct FakeClip {
        app: Option<App>,
        marker: Marker,
        /// Markers the app sets while its text is about to be read, in this order.
        late_markers: Vec<Marker>,
        text: Option<String>,
        markers_read: usize,
        texts_read: usize,
        formats: Formats,
        formats_read: usize,
    }

    impl FakeClip {
        fn new(app: Option<&str>, marker: Marker, text: &str) -> Self {
            Self {
                app: app.map(|id| App {
                    id: id.into(),
                    name: format!("{id} (name)"),
                }),
                marker,
                late_markers: Vec::new(),
                text: Some(text.into()),
                markers_read: 0,
                texts_read: 0,
                formats: Formats::default(),
                formats_read: 0,
            }
        }
    }

    impl ClipSource for FakeClip {
        fn source_app(&mut self) -> Option<App> {
            self.app.clone()
        }
        fn marker(&mut self) -> Marker {
            self.markers_read += 1;
            self.marker
        }
        fn read_text(&mut self, marker: Marker) -> Result<Option<String>, MarkerChanged> {
            if !self.late_markers.is_empty() {
                self.marker = self.late_markers.remove(0);
            }
            if self.marker != marker {
                return Err(MarkerChanged);
            }
            self.texts_read += 1;
            Ok(self.text.clone())
        }
        fn read_formats(&mut self) -> Formats {
            self.formats_read += 1;
            self.formats.clone()
        }
    }

    fn filter(ids: &[&str]) -> AppFilter {
        AppFilter::with_rules(
            ids.iter()
                .map(|id| App {
                    id: (*id).into(),
                    name: String::new(),
                })
                .collect(),
            false,
        )
    }

    const NOT_OWN: OwnWrites = OwnWrites {
        any: false,
        concealed: false,
    };

    #[test]
    fn excluded_app_is_never_read_and_leaves_an_excluded_hole() {
        let apps = filter(&["com.example.vault"]);
        for marker in [Marker::None, Marker::Holdable, Marker::Skip] {
            // Secret hold on: still excluded, nothing held.
            let mut clip = FakeClip::new(Some("com.example.vault"), marker, SECRET);
            assert!(matches!(
                look(&mut clip, &apps, true, NOT_OWN),
                Look::Excluded
            ));
            assert_eq!((clip.markers_read, clip.texts_read), (0, 0), "{marker:?}");
        }
        let c = db::open_in_memory().unwrap();
        sync::store::set_emitting(&c, true).unwrap();
        let mut g = HoleGate::default();
        let Outcome::Hole(hole) = ingest(&c, &mut g, Observed::Excluded, 100, 1_000).unwrap()
        else {
            panic!("expected a hole");
        };
        assert_eq!(hole.reason, HoleReason::Excluded);
        assert_eq!(hole.held_until, None);
        // A burst of writes from the same copy is one hole.
        assert_eq!(
            ingest(&c, &mut g, Observed::Excluded, 100, 1_300).unwrap(),
            Outcome::Ignored
        );
        assert_eq!(hole_reasons(&c), ["excluded"]);
        let items: i64 = c
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .unwrap();
        let ops: i64 = c
            .query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))
            .unwrap();
        assert_eq!((items, ops), (0, 0));
        // The hole does not name the app either (time + reason only).
        let payload = serde_json::to_string(&db::list_entries(&c, "", 10).unwrap()).unwrap();
        assert!(!payload.contains("vault"), "{payload}");
        // The app is remembered for the picker, in memory only.
        assert_eq!(apps.recent()[0].id, "com.example.vault");
    }

    #[test]
    fn other_apps_go_through_the_usual_checks() {
        let apps = filter(&["com.example.vault"]);
        let mut plain = FakeClip::new(Some("com.apple.TextEdit"), Marker::None, "hi");
        match look(&mut plain, &apps, true, NOT_OWN) {
            Look::Plain(Some(t)) => assert_eq!(t, "hi"),
            other => panic!("{other:?}"),
        }

        let mut pw = FakeClip::new(Some("com.example.other"), Marker::Holdable, SECRET);
        match look(&mut pw, &apps, true, NOT_OWN) {
            Look::Hold(Some(s)) => assert_eq!(s.as_str(), SECRET),
            other => panic!("{other:?}"),
        }
        let mut pw = FakeClip::new(Some("com.example.other"), Marker::Holdable, SECRET);
        assert!(matches!(
            look(&mut pw, &apps, false, NOT_OWN),
            Look::Concealed
        ));
        assert_eq!(pw.texts_read, 0, "not held: never read");
        let mut skip = FakeClip::new(None, Marker::Skip, SECRET);
        assert!(matches!(
            look(&mut skip, &apps, true, NOT_OWN),
            Look::Concealed
        ));
        assert_eq!(skip.texts_read, 0);

        // Our own paste into an excluded app (macOS reports the target as the source).
        let own = OwnWrites {
            any: true,
            concealed: false,
        };
        let mut ours = FakeClip::new(Some("com.example.vault"), Marker::None, "pasted");
        assert!(matches!(look(&mut ours, &apps, false, own), Look::Own));
        assert_eq!((ours.markers_read, ours.texts_read), (0, 0));
        // Unknown source app: never excluded.
        let mut unknown = FakeClip::new(None, Marker::None, "x");
        assert!(matches!(
            look(&mut unknown, &apps, false, NOT_OWN),
            Look::Plain(_)
        ));
        assert_eq!(apps.recent().len(), 3, "TextEdit, other, vault");
        // Concealed / excluded copies never get as far as their formatting.
        assert_eq!(
            pw.formats_read + skip.formats_read + ours.formats_read + unknown.formats_read,
            0
        );
    }

    /// The watcher looked while a password manager was still writing: the text
    /// was there, its marker not yet.
    #[test]
    fn a_marker_set_after_the_text_is_not_missed() {
        use Marker::{Holdable, Skip};
        let seen = |late: &[Marker], hold: bool, own: OwnWrites| {
            let mut clip = FakeClip::new(None, Marker::None, SECRET);
            clip.late_markers = late.to_vec();
            let seen = look(&mut clip, &filter(&[]), hold, own);
            (seen, clip.texts_read)
        };
        for (late, hold) in [
            (&[Skip][..], false),
            (&[Skip][..], true),
            (&[Holdable][..], false),
            // Holdable for a moment only: the second marker forbids reading.
            (&[Holdable, Skip][..], true),
        ] {
            assert!(
                matches!(seen(late, hold, NOT_OWN), (Look::Concealed, 0)),
                "{late:?}, hold: {hold}"
            );
        }
        match seen(&[Holdable], true, NOT_OWN) {
            (Look::Hold(Some(s)), 1) => assert_eq!(s.as_str(), SECRET),
            other => panic!("{other:?}"),
        }
        let own = OwnWrites {
            any: true,
            concealed: true,
        };
        assert!(matches!(seen(&[Skip], false, own), (Look::OwnConcealed, 0)));
        // A clipboard that never comes to rest is not recorded either.
        let restless = [Holdable, Marker::None, Holdable, Marker::None];
        assert!(matches!(
            seen(&restless, true, NOT_OWN),
            (Look::Concealed, 0)
        ));
    }

    // ------------------------------------------------------------ formats

    fn rich(html: &str) -> Formats {
        Formats::new(Some(html.as_bytes().to_vec()), Some(b"{\\rtf1 x}".to_vec()))
    }

    fn capture(c: &Connection, g: &mut HoleGate, clip: &mut FakeClip, now: i64) -> Outcome {
        let t = clip.read_text(Marker::None).unwrap().unwrap();
        let formats = formats_for(clip, &t);
        let observed = Observed::Text {
            text: &t,
            hash: db::hash_text(&t),
            formats: &formats,
        };
        ingest(c, g, observed, 100, now).unwrap()
    }

    #[test]
    fn text_is_captured_with_its_formatting() {
        let c = db::open_in_memory().unwrap();
        sync::store::set_emitting(&c, true).unwrap();
        let mut g = HoleGate::default();
        let mut clip = FakeClip::new(None, Marker::None, "Hello world");
        clip.formats = rich("<b>Hello</b> world");
        assert!(matches!(
            look(&mut clip, &filter(&[]), false, NOT_OWN),
            Look::Plain(_)
        ));
        assert!(matches!(
            capture(&c, &mut g, &mut clip, 1),
            Outcome::Saved { .. }
        ));
        let item = &db::list(&c, "", 10).unwrap()[0];
        assert!(item.rich);
        assert_eq!(item.preview, "Hello world", "previews stay plain");
        let v = serde_json::to_value(item).unwrap();
        assert_eq!(v["rich"], true);
        assert_eq!(
            db::payload(&c, item.id).unwrap(),
            Some(db::Payload::Text {
                text: "Hello world".into(),
                formats: rich("<b>Hello</b> world"),
            })
        );
        // Search is the text only (not the markup).
        assert_eq!(db::list(&c, "Hello", 10).unwrap().len(), 1);
        assert!(db::list(&c, "<b>", 10).unwrap().is_empty());

        // Same text again with other formatting: one item, newest formats.
        let mut again = FakeClip::new(None, Marker::None, "Hello world");
        again.formats = Formats::new(Some(b"<i>Hello world</i>".to_vec()), None);
        capture(&c, &mut g, &mut again, 2);
        let items = db::list(&c, "", 10).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].last_used_at, 2);
        assert_eq!(
            db::formats(&c, items[0].id).unwrap(),
            Formats::new(Some(b"<i>Hello world</i>".to_vec()), None)
        );
        // ...and as a plain copy: the newest copy had none.
        let mut plain = FakeClip::new(None, Marker::None, "Hello world");
        capture(&c, &mut g, &mut plain, 3);
        let item = &db::list(&c, "", 10).unwrap()[0];
        assert!(!item.rich);
        assert!(serde_json::to_value(item).unwrap().get("rich").is_none());
        // Deleting the item takes its formats along.
        let mut back = FakeClip::new(None, Marker::None, "Hello world");
        back.formats = rich("<u>x</u>");
        capture(&c, &mut g, &mut back, 4);
        let id = db::list(&c, "", 10).unwrap()[0].id;
        db::delete(&c, id).unwrap();
        let left: i64 = c
            .query_row("SELECT COUNT(*) FROM item_formats", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn formatting_is_not_read_for_holes_and_is_capped() {
        let c = db::open_in_memory().unwrap();
        let mut g = HoleGate::default();
        let mut blank = FakeClip::new(None, Marker::None, "  \n ");
        blank.formats = rich("<p> </p>");
        assert!(matches!(
            capture(&c, &mut g, &mut blank, 1),
            Outcome::Hole(_)
        ));
        assert_eq!(blank.formats_read, 0);
        let big = "x".repeat(db::MAX_TEXT_BYTES + 1);
        let mut large = FakeClip::new(None, Marker::None, &big);
        assert!(matches!(
            capture(&c, &mut g, &mut large, 2),
            Outcome::Hole(_)
        ));
        assert_eq!(large.formats_read, 0);

        // A format over 1 MB is dropped; the text and the other format stay.
        let mut huge = FakeClip::new(None, Marker::None, "table");
        huge.formats = Formats::new(
            Some(vec![b'<'; crate::formats::MAX_FORMAT_BYTES + 1]),
            Some(b"{\\rtf1 table}".to_vec()),
        );
        capture(&c, &mut g, &mut huge, 3);
        let id = db::list(&c, "", 10).unwrap()[0].id;
        assert_eq!(
            db::formats(&c, id).unwrap(),
            Formats::new(None, Some(b"{\\rtf1 table}".to_vec()))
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
            // Unencrypted, so the scan below can see what was stored.
            let c = db::open_unencrypted(&path).unwrap();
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

    // ------------------------------------------------------------ images

    use crate::images::tests::{png_of, sample};
    use crate::images::{ClipImage, Prepared};

    struct Env {
        _dir: tempfile::TempDir,
        root: std::path::PathBuf,
        db: Mutex<Connection>,
        store: ImageStore,
        gate: Mutex<HoleGate>,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("images");
        let c = db::open(
            &dir.path().join("history.sqlite3"),
            &crate::atrest::tests::test_key(),
        )
        .unwrap();
        sync::store::set_emitting(&c, true).unwrap();
        Env {
            store: crate::images::tests::store_in(dir.path()),
            root,
            _dir: dir,
            db: Mutex::new(c),
            gate: Mutex::new(HoleGate::default()),
        }
    }

    impl Env {
        fn copy(&self, img: &image::RgbaImage, max_items: u32, now: i64) -> Outcome {
            let Prepared::Image(d) = images::prepare(ClipImage::Png(png_of(img))) else {
                panic!("not an image")
            };
            store_image(&self.db, &self.store, &self.gate, d, max_items, now).unwrap()
        }

        fn files(&self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(&self.root)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        }

        fn items(&self) -> Vec<db::Item> {
            db::list(&self.db.lock().unwrap(), "", 100).unwrap()
        }

        fn sweep(&self) {
            self.store.sweep(&self.db.lock().unwrap()).unwrap();
        }
    }

    #[test]
    fn image_is_stored_as_files_and_deduped() {
        let e = env();
        let img = sample(640, 360, 1);
        assert_eq!(e.copy(&img, 100, 10), Outcome::Saved { queued: false });
        let items = e.items();
        assert_eq!(items.len(), 1);
        let it = &items[0];
        assert_eq!(it.content_type, db::ContentType::Image);
        assert_eq!(it.preview, "");
        let info = it.image.as_ref().unwrap();
        assert_eq!((info.width, info.height), (640, 360));
        let key = info
            .thumb_url
            .rsplit('/')
            .next()
            .unwrap()
            .strip_suffix(".thumb.png")
            .unwrap()
            .to_string();
        assert_eq!(
            e.files(),
            [format!("{key}.png.enc"), format!("{key}.thumb.png.enc")]
        );
        // Sealed on disk; the PNG only exists in memory.
        let raw = std::fs::read(e.store.full_path(&key)).unwrap();
        assert!(image::load_from_memory(&raw).is_err());
        let png = e.store.read_png(&key).unwrap();
        assert_eq!(info.bytes, png.len() as i64);
        let thumb =
            image::load_from_memory(&e.store.serve_thumb(&format!("/{key}.thumb.png")).unwrap())
                .unwrap();
        assert_eq!((thumb.width(), thumb.height()), (192, 108));
        // Nothing in SQLite but metadata.
        let content: String =
            e.db.lock()
                .unwrap()
                .query_row("SELECT content FROM items", [], |r| r.get(0))
                .unwrap();
        assert_eq!(content, "");

        // Copying the same pixels again bumps the row; no new files.
        e.copy(&sample(10, 10, 9), 100, 20);
        assert_eq!(e.copy(&img, 100, 30), Outcome::Saved { queued: false });
        let items = e.items();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].image.as_ref().unwrap().width, 640);
        assert_eq!((items[0].created_at, items[0].last_used_at), (10, 30));
        assert_eq!(e.files().len(), 4);
        // Pasting goes back to the same PNG.
        assert_eq!(
            db::payload(&e.db.lock().unwrap(), items[0].id).unwrap(),
            Some(db::Payload::Image { key })
        );
    }

    #[test]
    fn images_are_not_synced_by_default_nor_searchable() {
        let e = env();
        e.copy(&sample(20, 20, 1), 100, 1);
        let c = e.db.lock().unwrap();
        let id = db::list(&c, "", 10).unwrap()[0].id;
        let ops = |c: &Connection| -> i64 {
            c.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(ops(&c), 0);
        db::toggle_pin(&c, id).unwrap();
        assert!(!sync::store::record_pin(&c, id, true).unwrap());
        assert!(!sync::store::record_delete(&c, id).unwrap());
        assert_eq!(sync::store::reconcile(&c).unwrap(), 0);
        assert_eq!(sync::store::queue_snapshot(&c).unwrap(), 0);
        db::toggle_pin(&c, id).unwrap();
        assert_eq!(sync::store::record_clear_unpinned(&c).unwrap(), 0);
        assert_eq!(ops(&c), 0);
        // Not a search result, even for an empty-content match.
        assert!(db::list(&c, "a", 10).unwrap().is_empty());
        assert!(db::list(&c, "png", 10).unwrap().is_empty());
        assert_eq!(db::content(&c, id).unwrap(), None);
    }

    #[test]
    fn prune_and_clear_delete_image_files() {
        let e = env();
        for i in 0..4u8 {
            e.copy(&sample(16, 16, i), 100, i64::from(i));
        }
        assert_eq!(e.files().len(), 8);
        // A 5th copy with max 3: the two oldest go, files included.
        e.copy(&sample(16, 16, 9), 3, 10);
        e.sweep();
        assert_eq!(e.items().len(), 3);
        assert_eq!(e.files().len(), 6);

        let c = e.db.lock().unwrap();
        let pinned = db::list(&c, "", 10).unwrap()[2].id;
        db::toggle_pin(&c, pinned).unwrap();
        db::clear_unpinned(&c).unwrap();
        e.store.sweep(&c).unwrap();
        drop(c);
        assert_eq!(e.items().len(), 1);
        assert_eq!(e.files().len(), 2, "pinned image keeps its files");

        let id = e.items()[0].id;
        db::delete(&e.db.lock().unwrap(), id).unwrap();
        e.sweep();
        assert!(e.files().is_empty());
    }

    #[test]
    fn recopy_after_delete_keeps_files() {
        let e = env();
        let img = sample(30, 30, 3);
        e.copy(&img, 100, 1);
        let id = e.items()[0].id;
        db::delete(&e.db.lock().unwrap(), id).unwrap();
        // Copied again before the sweep ran: the new row owns the files.
        e.copy(&img, 100, 2);
        e.sweep();
        assert_eq!(e.items().len(), 1);
        assert_eq!(e.files().len(), 2);
    }

    #[test]
    fn orphan_files_are_removed_at_startup() {
        let e = env();
        e.copy(&sample(8, 8, 1), 100, 1);
        let keep = e.files();
        let orphan = "ffffffffffffffffffffffffffffffff";
        for name in [
            format!("{orphan}.png.enc"),
            format!("{orphan}.thumb.png.enc"),
            format!("{orphan}.png.tmp"),
            "notes.txt".to_string(),
        ] {
            std::fs::write(e.root.join(name), b"x").unwrap();
        }
        let n = e.store.cleanup_orphans(&e.db.lock().unwrap()).unwrap();
        assert_eq!(n, 4);
        assert_eq!(e.files(), keep);
    }

    #[test]
    fn too_large_image_is_a_hole() {
        let e = env();
        let c = e.db.lock().unwrap();
        let mut g = e.gate.lock().unwrap();
        assert!(matches!(
            images::prepare(ClipImage::Png(png_of(&image::RgbaImage::new(8193, 2)))),
            Prepared::TooLarge
        ));
        let out = ingest(
            &c,
            &mut g,
            Observed::Skipped(HoleReason::TooLarge, None),
            100,
            1,
        )
        .unwrap();
        assert!(matches!(
            out,
            Outcome::Hole(Hole {
                reason: HoleReason::TooLarge,
                ..
            })
        ));
        assert_eq!(hole_reasons(&c), ["too_large"]);
        drop((c, g));
        assert!(e.items().is_empty());
        assert!(e.files().is_empty());
    }

    #[test]
    fn remote_ops_leave_images_alone() {
        let e = env();
        e.copy(&sample(12, 12, 4), 100, 5);
        let a = db::open_in_memory().unwrap();
        sync::store::set_emitting(&a, true).unwrap();
        for i in 0..3 {
            let t = format!("remote {i}");
            db::save(&a, &t, 10 + i).unwrap();
            sync::store::record_add(&a, &t, 10 + i).unwrap();
        }
        let c = e.db.lock().unwrap();
        for (_, op) in sync::store::outbox_after(&a, 0, usize::MAX).unwrap() {
            sync::store::apply_remote(&c, &op, 100).unwrap();
        }
        let items = db::list(&c, "", 100).unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[3].content_type, db::ContentType::Image);
    }

    /// Needs an X display and `xclip`:
    /// `xvfb-run cargo test -- --ignored --test-threads=1 formats_roundtrip_on_x11`
    /// (one clipboard: not in parallel with `restore_roundtrip_on_x11`).
    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    #[ignore]
    fn formats_roundtrip_on_x11() {
        use crate::commands::{write_text_entry, OsWriter, PasteMode};
        let xclip = |target: &str| {
            let out = std::process::Command::new("xclip")
                .args(["-selection", "clipboard", "-o", "-t", target])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        // Another app copies rich text (arboard offers text + text/html).
        let mut cb = arboard::Clipboard::new().unwrap();
        cb.set()
            .html("<b>Bold</b> move", Some("Bold move"))
            .unwrap();
        let mut clip = OsClip::default();
        let text = clip.read_text(Marker::None).unwrap().unwrap();
        assert_eq!(text, "Bold move");
        let formats = formats_for(&mut clip, &text);
        assert_eq!(formats.html.as_deref(), Some(&b"<b>Bold</b> move"[..]));
        let c = db::open_in_memory().unwrap();
        let observed = Observed::Text {
            text: &text,
            hash: db::hash_text(&text),
            formats: &formats,
        };
        ingest(&c, &mut HoleGate::default(), observed, 100, 1).unwrap();
        let id = db::list(&c, "", 1).unwrap()[0].id;
        let Some(db::Payload::Text { text, formats }) = db::payload(&c, id).unwrap() else {
            panic!("text payload");
        };
        cb.set_text("something else").unwrap();
        assert!(!xclip("TARGETS").contains("text/html"));

        // Enter: text and HTML, as other apps see them.
        write_text_entry(&mut OsWriter, &text, &formats, PasteMode::Paste).unwrap();
        assert!(
            xclip("TARGETS").contains("text/html"),
            "{}",
            xclip("TARGETS")
        );
        assert_eq!(xclip("text/html"), "<b>Bold</b> move");
        assert_eq!(xclip("UTF8_STRING"), "Bold move");
        // Shift+Enter: the text only.
        write_text_entry(&mut OsWriter, &text, &formats, PasteMode::Plain).unwrap();
        assert!(
            !xclip("TARGETS").contains("text/html"),
            "{}",
            xclip("TARGETS")
        );
        assert_eq!(xclip("UTF8_STRING"), "Bold move");
    }
}

/// The watcher at work on the real clipboard.
#[cfg(all(test, windows))]
mod clipboard_tests {
    use super::*;
    use crate::db::Settings;
    use crate::images::ImageCipher;
    use crate::pause::Pause;

    fn copy(text: &str) {
        for _ in 0..100 {
            let set = || arboard::Clipboard::new()?.set_text(text);
            if platform::exclusive(set).is_ok() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("the clipboard stays busy");
    }

    fn wait_for(what: &str, done: impl Fn() -> bool) {
        for _ in 0..500 {
            if done() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("still waiting: {what}");
    }

    #[test]
    #[ignore]
    fn nothing_copied_during_a_timed_pause_is_recorded() {
        let app = tauri::Builder::default()
            .any_thread()
            .build(tauri::generate_context!())
            .unwrap();
        let app = app.handle();
        let dir = tempfile::tempdir().unwrap();
        let cipher = ImageCipher::new(&crate::atrest::tests::test_key());
        app.manage(AppState::new(
            db::open_in_memory().unwrap(),
            ImageStore::new(dir.path().into(), cipher).unwrap(),
            &Settings::default(),
            Arc::new(|| {}),
        ));
        let state = app.state::<AppState>();
        let recorded = || -> Vec<String> {
            let items = db::list(&state.db(), "", 10).unwrap();
            items.into_iter().map(|i| i.preview).collect()
        };
        let copy_recorded = |text: &str| {
            copy(text);
            wait_for(text, || recorded().first().is_some_and(|t| t == text));
        };
        spawn(app.clone());
        thread::sleep(POLL_INTERVAL);
        copy_recorded("before");

        for after in ["after 1", "after 2", "after 3"] {
            // The watcher has just finished a round. In its next one, this pause
            // ends between noticing a copy and looking at it.
            let end = now_ms() + (POLL_INTERVAL + SETTLE / 2).as_millis() as i64;
            pause::set(app, Pause::Until(end)).unwrap();
            while now_ms() < end - 5 {
                copy("during");
                thread::sleep(Duration::from_millis(5));
            }
            wait_for("the end of the pause", || state.pause() == Pause::Off);
            copy_recorded(after);
        }
        assert_eq!(recorded(), ["after 3", "after 2", "after 1", "before"]);
        let stored = db::load_settings(&state.db()).unwrap();
        assert_eq!((stored.paused, stored.paused_until), (false, None));

        // The watcher outlives the test: keep it off the other tests' clipboard.
        pause::set(app, Pause::UntilResumed).unwrap();
    }
}
