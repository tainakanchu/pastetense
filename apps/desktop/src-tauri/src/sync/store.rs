//! Sync bookkeeping in the local SQLite file: per-item merge state, outbox of
//! local ops, per-device dedupe cursors, and small key/value metadata.
//!
//! Text items take part whenever sync is on. Image items (`items.kind =
//! 'image'`) only with image sync on and Drive in the mode (`emit_images`):
//! their ops carry metadata, the PNG goes up as an encrypted blob (queued in
//! `sync_blob_upload`) and a remote image only appears once its blob was
//! downloaded (`sync_image_pending`). Images over `SYNC_MAX_IMAGE_BYTES` stay
//! local. An image already in the merge state keeps syncing pins / deletes.

use rusqlite::{params, Connection, OptionalExtension};

use super::op::{item_id, Change, Clock, Content, Hlc, ItemState, Op, OpKind};
use crate::db;
use crate::formats::Formats;

/// Larger texts stay local-only (keeps relay messages well below 1 MiB).
/// A text's formats travel with it only while text and formats together stay
/// within this too; otherwise the text syncs alone (see `OpKind::Add::fmt`).
pub const SYNC_MAX_TEXT_BYTES: usize = 128 * 1024;
/// Larger images (PNG size) stay local-only.
pub const SYNC_MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// A blob that cannot be downloaded this many times is given up on
/// (retries back off from 10 s to an hour: about half a day in all).
const MAX_FETCH_TRIES: i64 = 20;
const FETCH_RETRY_MS: i64 = 10_000;
const FETCH_RETRY_MAX_MS: i64 = 60 * 60 * 1000;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS sync_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
-- Merge state per item id. Survives local deletion / pruning (tombstones).
CREATE TABLE IF NOT EXISTS sync_items (
    uid      TEXT PRIMARY KEY,
    hash     INTEGER,
    live_hlc TEXT,
    live     INTEGER NOT NULL DEFAULT 0,
    pin_hlc  TEXT,
    pinned   INTEGER NOT NULL DEFAULT 0,
    used_at  INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS sync_items_hash ON sync_items(hash);
-- Local ops not yet handed to every transport. seq = this device's op sequence.
CREATE TABLE IF NOT EXISTS sync_outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    op  TEXT NOT NULL
);
-- Highest applied seq per remote device (dedupe).
CREATE TABLE IF NOT EXISTS sync_seen (
    device TEXT PRIMARY KEY,
    seq    INTEGER NOT NULL
);
-- Image sync: remote images whose blob is still to download,
CREATE TABLE IF NOT EXISTS sync_image_pending (
    uid   TEXT PRIMARY KEY,
    w     INTEGER NOT NULL,
    h     INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    tries INTEGER NOT NULL DEFAULT 0,
    -- Not retried before this time (ms): the blob may simply not be uploaded yet.
    next_at INTEGER NOT NULL DEFAULT 0
);
-- local images whose blob is still to upload,
CREATE TABLE IF NOT EXISTS sync_blob_upload (
    uid TEXT PRIMARY KEY
);
-- and the blobs this device uploaded (only the uploader deletes a blob).
CREATE TABLE IF NOT EXISTS sync_blob_owned (
    blob TEXT PRIMARY KEY,
    uid  TEXT NOT NULL
);
"#;

type Result<T> = rusqlite::Result<T>;

/// Columns added after the first release of `SCHEMA` (called by `db::migrate`).
pub fn migrate(conn: &Connection) -> Result<()> {
    // 0.1.7: HLC of the last formats applied to the item (see `OpKind::Add::fmt`).
    let has_fmt: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM pragma_table_info('sync_items') WHERE name = 'fmt_hlc'",
        [],
        |r| r.get(0),
    )?;
    if !has_fmt {
        conn.execute_batch("ALTER TABLE sync_items ADD COLUMN fmt_hlc TEXT;")?;
    }
    Ok(())
}

pub fn now_ms() -> i64 {
    crate::watcher::now_ms()
}

// ---------------------------------------------------------------- metadata

pub fn meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.query_row("SELECT value FROM sync_meta WHERE key = ?1", [key], |r| {
        r.get(0)
    })
    .optional()
}

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO sync_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub fn del_meta(conn: &Connection, key: &str) -> Result<()> {
    conn.execute("DELETE FROM sync_meta WHERE key = ?1", [key])?;
    Ok(())
}

fn meta_u64(conn: &Connection, key: &str) -> Result<u64> {
    Ok(meta(conn, key)?.and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// Random 64-bit device id (hex), created on first use.
pub fn device_id(conn: &Connection) -> Result<String> {
    if let Some(id) = meta(conn, "device_id")? {
        return Ok(id);
    }
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let id = hex::encode(b);
    set_meta(conn, "device_id", &id)?;
    Ok(id)
}

pub fn group_id(conn: &Connection) -> Result<Option<String>> {
    meta(conn, "group_id")
}

/// Switch to a new sync group. Merge state and cursors of the previous group
/// are discarded (the history itself is kept). Returns true if it changed.
pub fn set_group(conn: &Connection, group: &str) -> Result<bool> {
    if group_id(conn)?.as_deref() == Some(group) {
        return Ok(false);
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(
        "DELETE FROM sync_items; DELETE FROM sync_outbox; DELETE FROM sync_seen;
         DELETE FROM sync_image_pending; DELETE FROM sync_blob_upload; DELETE FROM sync_blob_owned;
         DELETE FROM sync_meta WHERE key LIKE 'pushed.%' OR key LIKE 'ckpt.%' OR key = 'trimmed';",
    )?;
    set_meta(&tx, "group_id", group)?;
    tx.commit()?;
    Ok(true)
}

/// After every file was deleted from Drive ("delete the sync data on Drive"):
/// forget Drive's page token and the blobs this device uploaded, drop images
/// still waiting for a blob (none will come), and, while sync is on, queue
/// this device's whole state again (a snapshot, plus the blobs of its live
/// images) so the next push re-creates it on Drive. Seen cursors are kept, so
/// nothing is applied twice; the history itself is untouched. Returns the
/// snapshot's outbox range.
pub fn reset_drive_state(conn: &Connection, transport: &str) -> Result<Option<(u64, u64)>> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM sync_meta WHERE key = ?1",
        [format!("ckpt.{transport}")],
    )?;
    tx.execute_batch("DELETE FROM sync_blob_owned; DELETE FROM sync_image_pending;")?;
    let requeue = is_emitting(&tx)? && group_id(&tx)?.is_some();
    if requeue && is_emitting_images(&tx)? {
        tx.execute(
            "INSERT OR IGNORE INTO sync_blob_upload (uid)
             SELECT s.uid FROM sync_items s
             JOIN items i ON i.kind = 'image' AND i.image_key = s.uid
             WHERE s.live = 1 AND i.bytes BETWEEN 1 AND ?1",
            [SYNC_MAX_IMAGE_BYTES as i64],
        )?;
    }
    tx.commit()?;
    if requeue {
        queue_snapshot_range(conn)
    } else {
        Ok(None)
    }
}

/// Whether local changes are being recorded as ops.
pub fn is_emitting(conn: &Connection) -> Result<bool> {
    Ok(meta(conn, "emit")?.as_deref() == Some("1"))
}

pub fn set_emitting(conn: &Connection, on: bool) -> Result<()> {
    set_meta(conn, "emit", if on { "1" } else { "0" })
}

/// Whether local images are being recorded as ops too (image sync on, Drive in the mode).
pub fn is_emitting_images(conn: &Connection) -> Result<bool> {
    Ok(is_emitting(conn)? && meta(conn, "emit_images")?.as_deref() == Some("1"))
}

pub fn set_emitting_images(conn: &Connection, on: bool) -> Result<()> {
    set_meta(conn, "emit_images", if on { "1" } else { "0" })
}

fn load_clock(conn: &Connection) -> Result<Clock> {
    let mut clock = Clock::new(device_id(conn)?);
    if let Some(v) = meta(conn, "hlc")? {
        if let Some((w, c)) = v.split_once(':') {
            clock.wall = w.parse().unwrap_or(0);
            clock.counter = c.parse().unwrap_or(0);
        }
    }
    Ok(clock)
}

fn save_clock(conn: &Connection, c: &Clock) -> Result<()> {
    set_meta(conn, "hlc", &format!("{}:{}", c.wall, c.counter))
}

// ---------------------------------------------------------------- item state

fn parse_reg(hlc: Option<String>, value: bool) -> Option<(Hlc, bool)> {
    hlc.and_then(|h| h.parse().ok()).map(|h| (h, value))
}

fn load_state(conn: &Connection, uid: &str) -> Result<Option<(ItemState, Option<i64>)>> {
    conn.query_row(
        "SELECT hash, live_hlc, live, pin_hlc, pinned, used_at FROM sync_items WHERE uid = ?1",
        [uid],
        |r| {
            Ok((
                ItemState {
                    live: parse_reg(r.get(1)?, r.get(2)?),
                    pinned: parse_reg(r.get(3)?, r.get(4)?),
                    used_at: r.get(5)?,
                },
                r.get::<_, Option<i64>>(0)?,
            ))
        },
    )
    .optional()
}

fn save_state(conn: &Connection, uid: &str, s: &ItemState, hash: Option<i64>) -> Result<()> {
    let split = |reg: &Option<(Hlc, bool)>| match reg {
        Some((h, v)) => (Some(h.to_string()), *v),
        None => (None, false),
    };
    let (live_hlc, live) = split(&s.live);
    let (pin_hlc, pinned) = split(&s.pinned);
    conn.execute(
        "INSERT INTO sync_items (uid, hash, live_hlc, live, pin_hlc, pinned, used_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(uid) DO UPDATE SET hash = excluded.hash, live_hlc = excluded.live_hlc,
             live = excluded.live, pin_hlc = excluded.pin_hlc, pinned = excluded.pinned,
             used_at = excluded.used_at",
        params![uid, hash, live_hlc, live, pin_hlc, pinned, s.used_at],
    )?;
    Ok(())
}

// ---------------------------------------------------------------- local ops

fn push_outbox(conn: &Connection, op: &Op) -> Result<()> {
    let json = serde_json::to_string(op)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    conn.execute("INSERT INTO sync_outbox (op) VALUES (?1)", [json])?;
    Ok(())
}

/// Stamp a local change, fold it into the merge state and queue it for sending.
fn record(conn: &Connection, kind: OpKind, hash: i64) -> Result<bool> {
    if !is_emitting(conn)? {
        return Ok(false);
    }
    let tx = conn.unchecked_transaction()?;
    let mut clock = load_clock(&tx)?;
    let op = Op {
        hlc: clock.tick(now_ms().max(0) as u64),
        kind,
    };
    save_clock(&tx, &clock)?;
    let (mut state, _) = load_state(&tx, op.id())?.unwrap_or_default();
    state.apply(&op);
    save_state(&tx, op.id(), &state, Some(hash))?;
    if let OpKind::Add { fmt: Some(_), .. } = &op.kind {
        set_fmt_hlc(&tx, op.id(), &op.hlc)?;
    }
    push_outbox(&tx, &op)?;
    tx.commit()?;
    Ok(true)
}

/// A text was captured or used again (paste). Returns true if an op was
/// queued. The op carries the formats stored with the text in the history
/// (call after saving it) when both fit `SYNC_MAX_TEXT_BYTES` together.
pub fn record_add(conn: &Connection, text: &str, used_at: i64) -> Result<bool> {
    if text.len() > SYNC_MAX_TEXT_BYTES {
        return Ok(false);
    }
    let hash = db::hash_text(text);
    let kind = OpKind::Add {
        id: item_id(text),
        text: text.to_string(),
        used: used_at,
        fmt: local_formats(conn, hash)?.and_then(|f| sync_formats(text, f)),
    };
    record(conn, kind, hash)
}

/// The formats of the local text item with `hash` (`None`: no such item).
fn local_formats(conn: &Connection, hash: i64) -> Result<Option<Formats>> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT id FROM items WHERE hash = ?1 AND kind = 'text'",
            [hash],
            |r| r.get(0),
        )
        .optional()?;
    id.map(|id| db::formats(conn, id)).transpose()
}

/// The formats an `Add` of `text` may carry: all of them, or none at all
/// (`None` = not sent) when text and formats exceed `SYNC_MAX_TEXT_BYTES`.
fn sync_formats(text: &str, formats: Formats) -> Option<Formats> {
    (text.len() + formats.len() <= SYNC_MAX_TEXT_BYTES).then_some(formats)
}

fn fmt_hlc(conn: &Connection, uid: &str) -> Result<Option<Hlc>> {
    let v: Option<Option<String>> = conn
        .query_row(
            "SELECT fmt_hlc FROM sync_items WHERE uid = ?1",
            [uid],
            |r| r.get(0),
        )
        .optional()?;
    Ok(v.flatten().and_then(|h| h.parse().ok()))
}

fn set_fmt_hlc(conn: &Connection, uid: &str, hlc: &Hlc) -> Result<()> {
    conn.execute(
        "UPDATE sync_items SET fmt_hlc = ?2 WHERE uid = ?1",
        params![uid, hlc.to_string()],
    )?;
    Ok(())
}

/// An image of the local history, as an `AddImage` would describe it.
struct LocalImage {
    w: u32,
    h: u32,
    bytes: i64,
    hash: i64,
}

fn local_image(conn: &Connection, key: &str) -> Result<Option<LocalImage>> {
    conn.query_row(
        "SELECT width, height, bytes, hash FROM items WHERE image_key = ?1 AND kind = 'image'",
        [key],
        |r| {
            Ok(LocalImage {
                w: r.get::<_, Option<u32>>(0)?.unwrap_or(0),
                h: r.get::<_, Option<u32>>(1)?.unwrap_or(0),
                bytes: r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                hash: r.get(3)?,
            })
        },
    )
    .optional()
}

fn image_syncable(bytes: i64) -> bool {
    (1..=SYNC_MAX_IMAGE_BYTES as i64).contains(&bytes)
}

/// An image was captured or used again (paste). Returns true if an op was
/// queued; its blob is queued for upload unless this device uploaded it already.
pub fn record_add_image(conn: &Connection, key: &str, used_at: i64) -> Result<bool> {
    if !is_emitting_images(conn)? {
        return Ok(false);
    }
    let Some(img) = local_image(conn, key)?.filter(|i| image_syncable(i.bytes)) else {
        return Ok(false);
    };
    let kind = OpKind::AddImage {
        id: key.to_string(),
        w: img.w,
        h: img.h,
        bytes: img.bytes,
        used: used_at,
    };
    let queued = record(conn, kind, img.hash)?;
    if queued {
        conn.execute(
            "INSERT OR IGNORE INTO sync_blob_upload (uid)
             SELECT ?1 WHERE NOT EXISTS (SELECT 1 FROM sync_blob_owned WHERE uid = ?1)",
            [key],
        )?;
    }
    Ok(queued)
}

/// Sync id and hash of a history row, if its changes are synced: texts up to
/// the size limit; images while image sync is on (or already known to the merge state).
fn row_uid(conn: &Connection, row_id: i64) -> Result<Option<(String, i64)>> {
    type Row = (String, String, i64, Option<String>, Option<i64>);
    let row: Option<Row> = conn
        .query_row(
            "SELECT kind, content, hash, image_key, bytes FROM items WHERE id = ?1",
            [row_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    Ok(match row {
        Some((kind, text, hash, _, _)) if kind == "text" => {
            (text.len() <= SYNC_MAX_TEXT_BYTES).then(|| (item_id(&text), hash))
        }
        Some((_, _, hash, Some(key), bytes)) => {
            let syncable = is_emitting_images(conn)? && image_syncable(bytes.unwrap_or(0));
            (syncable || load_state(conn, &key)?.is_some()).then_some((key, hash))
        }
        _ => None,
    })
}

pub fn record_pin(conn: &Connection, row_id: i64, pinned: bool) -> Result<bool> {
    if !is_emitting(conn)? {
        return Ok(false);
    }
    let Some((id, hash)) = row_uid(conn, row_id)? else {
        return Ok(false);
    };
    record(conn, OpKind::Pin { id, pinned }, hash)
}

/// Call *before* deleting the row.
pub fn record_delete(conn: &Connection, row_id: i64) -> Result<bool> {
    if !is_emitting(conn)? {
        return Ok(false);
    }
    let Some((id, hash)) = row_uid(conn, row_id)? else {
        return Ok(false);
    };
    record(conn, OpKind::Delete { id }, hash)
}

/// Call *before* clearing: tombstones every unpinned row.
pub fn record_clear_unpinned(conn: &Connection) -> Result<usize> {
    if !is_emitting(conn)? {
        return Ok(0);
    }
    let ids: Vec<i64> = conn
        .prepare("SELECT id FROM items WHERE pinned = 0")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_>>()?;
    let mut n = 0;
    for id in ids {
        n += usize::from(record_delete(conn, id)?);
    }
    Ok(n)
}

/// Emit ops for local rows the merge state does not know about yet (captured
/// while sync was off, or before the first sync). Deletions made while sync
/// was off cannot be detected and are not propagated.
pub fn reconcile(conn: &Connection) -> Result<usize> {
    if !is_emitting(conn)? {
        return Ok(0);
    }
    let rows: Vec<(i64, bool, i64, bool, bool, bool)> = conn
        .prepare(
            "SELECT i.id, i.pinned, i.last_used_at, s.uid IS NOT NULL,
                    COALESCE(s.live, 0) = 1 AND COALESCE(s.used_at, 0) >= i.last_used_at,
                    COALESCE(s.pinned, 0) = i.pinned
             FROM items i LEFT JOIN sync_items s ON s.hash = i.hash
             WHERE i.kind = 'text' AND length(CAST(i.content AS BLOB)) <= ?1
               AND (s.uid IS NULL OR s.live = 0 OR s.used_at < i.last_used_at
                    OR s.pinned != i.pinned)",
        )?
        .query_map([SYNC_MAX_TEXT_BYTES as i64], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<Result<_>>()?;
    let mut n = 0;
    for (id, pinned, used, known, add_ok, pin_ok) in rows {
        if !known || !add_ok {
            if let Some(text) = db::content(conn, id)? {
                n += usize::from(record_add(conn, &text, used)?);
            }
        }
        if !pin_ok {
            n += usize::from(record_pin(conn, id, pinned)?);
        }
    }
    if is_emitting_images(conn)? {
        n += reconcile_images(conn)?;
    }
    Ok(n)
}

/// `reconcile` for images (image sync on): same conditions, matched by key.
fn reconcile_images(conn: &Connection) -> Result<usize> {
    let rows: Vec<(i64, String, bool, i64, bool, bool, bool)> = conn
        .prepare(
            "SELECT i.id, i.image_key, i.pinned, i.last_used_at, s.uid IS NOT NULL,
                    COALESCE(s.live, 0) = 1 AND COALESCE(s.used_at, 0) >= i.last_used_at,
                    COALESCE(s.pinned, 0) = i.pinned
             FROM items i LEFT JOIN sync_items s ON s.uid = i.image_key
             WHERE i.kind = 'image' AND i.image_key IS NOT NULL
               AND i.bytes BETWEEN 1 AND ?1
               AND (s.uid IS NULL OR s.live = 0 OR s.used_at < i.last_used_at
                    OR s.pinned != i.pinned)",
        )?
        .query_map([SYNC_MAX_IMAGE_BYTES as i64], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<Result<_>>()?;
    let mut n = 0;
    for (id, key, pinned, used, known, add_ok, pin_ok) in rows {
        if !known || !add_ok {
            n += usize::from(record_add_image(conn, &key, used)?);
        }
        if !pin_ok {
            n += usize::from(record_pin(conn, id, pinned)?);
        }
    }
    Ok(n)
}

/// Re-queue the complete merge state (original HLCs, so it can never override
/// newer information). Used when a transport missed trimmed ops or a peer asks.
pub fn queue_snapshot(conn: &Connection) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    let rows: Vec<(String, Option<i64>)> = tx
        .prepare("SELECT uid, hash FROM sync_items")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_>>()?;
    let mut n = 0;
    for (uid, hash) in rows {
        let Some((state, _)) = load_state(&tx, &uid)? else {
            continue;
        };
        let live = match (state.is_live(), hash) {
            (true, Some(h)) => live_content(&tx, &uid, h)?,
            _ => None,
        };
        let content = match &live {
            Some(Live::Text(t)) => Some(Content::Text(t)),
            Some(Live::Image { w, h, bytes }) => Some(Content::Image {
                w: *w,
                h: *h,
                bytes: *bytes,
            }),
            None => None,
        };
        let mut ops = state.to_ops(&uid, content);
        if let (Some(Live::Text(text)), Some(h)) = (&live, hash) {
            with_snapshot_formats(&tx, &uid, text, h, &mut ops)?;
        }
        for op in ops {
            push_outbox(&tx, &op)?;
            n += 1;
        }
    }
    tx.commit()?;
    Ok(n)
}

/// Formats in a snapshot keep the HLC they were applied with: on the `Add`
/// itself when that is the same HLC, else as a second, older `Add` (which
/// changes nothing but the formats on a replica that has older ones).
fn with_snapshot_formats(
    conn: &Connection,
    uid: &str,
    text: &str,
    hash: i64,
    ops: &mut Vec<Op>,
) -> Result<()> {
    let (Some(fhlc), Some(formats)) = (fmt_hlc(conn, uid)?, local_formats(conn, hash)?) else {
        return Ok(());
    };
    let Some(formats) = sync_formats(text, formats) else {
        return Ok(());
    };
    let Some(add) = ops
        .iter_mut()
        .find(|o| matches!(o.kind, OpKind::Add { .. }))
    else {
        return Ok(());
    };
    if add.hlc == fhlc {
        if let OpKind::Add { fmt, .. } = &mut add.kind {
            *fmt = Some(formats);
        }
        return Ok(());
    }
    let mut older = add.clone();
    older.hlc = fhlc;
    if let OpKind::Add { fmt, .. } = &mut older.kind {
        *fmt = Some(formats);
    }
    ops.push(older);
    Ok(())
}

/// What a live item's `Add` / `AddImage` needs (owned).
enum Live {
    Text(String),
    Image { w: u32, h: u32, bytes: i64 },
}

/// The content of a live item: its history row, or for an image whose blob is
/// still being fetched, the metadata it arrived with (so it is not dropped
/// from snapshots meanwhile).
fn live_content(conn: &Connection, uid: &str, hash: i64) -> Result<Option<Live>> {
    type Row = (
        String,
        String,
        Option<String>,
        Option<u32>,
        Option<u32>,
        Option<i64>,
    );
    let row: Option<Row> = conn
        .query_row(
            "SELECT kind, content, image_key, width, height, bytes FROM items WHERE hash = ?1",
            [hash],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    match row {
        Some((kind, text, ..)) if kind == "text" => return Ok(Some(Live::Text(text))),
        Some((_, _, Some(key), w, h, bytes)) if key == uid => {
            let bytes = bytes.unwrap_or(0);
            if image_syncable(bytes) {
                return Ok(Some(Live::Image {
                    w: w.unwrap_or(0),
                    h: h.unwrap_or(0),
                    bytes,
                }));
            }
        }
        _ => {}
    }
    conn.query_row(
        "SELECT w, h, bytes FROM sync_image_pending WHERE uid = ?1",
        [uid],
        |r| {
            Ok(Live::Image {
                w: r.get(0)?,
                h: r.get(1)?,
                bytes: r.get(2)?,
            })
        },
    )
    .optional()
}

/// `queue_snapshot`, returning the outbox seqs it used (`None` if nothing was queued).
pub fn queue_snapshot_range(conn: &Connection) -> Result<Option<(u64, u64)>> {
    let n = queue_snapshot(conn)? as u64;
    if n == 0 {
        return Ok(None);
    }
    let head = outbox_head(conn)?;
    Ok(Some((head + 1 - n, head)))
}

// ---------------------------------------------------------------- remote ops

/// Merge a remote op and update the visible history. Returns true if the
/// visible history changed. Never touches the clipboard.
pub fn apply_remote(conn: &Connection, op: &Op, max_items: u32) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let mut clock = load_clock(&tx)?;
    clock.observe(&op.hlc, now_ms().max(0) as u64);
    save_clock(&tx, &clock)?;

    let (mut state, mut hash) = load_state(&tx, op.id())?.unwrap_or_default();
    let content = match &op.kind {
        OpKind::Add { text, .. } => {
            hash = Some(db::hash_text(text));
            Some(Content::Text(text))
        }
        OpKind::AddImage {
            id, w, h, bytes, ..
        } => {
            hash = crate::images::hash_of_key(id).or(hash);
            Some(Content::Image {
                w: *w,
                h: *h,
                bytes: *bytes,
            })
        }
        _ => None,
    };
    let change = state.apply(op);
    save_state(&tx, op.id(), &state, hash)?;
    let mut changed = match hash {
        Some(h) => materialize(&tx, op.id(), &state, h, change, content, max_items)?,
        None => false,
    };
    if let (OpKind::Add { fmt: Some(f), .. }, Some(h)) = (&op.kind, hash) {
        changed |= apply_formats(&tx, op.id(), &op.hlc, h, f)?;
    }
    tx.commit()?;
    Ok(changed)
}

/// Formats from a remote `Add`: taken if newer than the last formats applied
/// (by HLC), and stored with the item if it is in the history. Returns true
/// if the item's visible "has formatting" state may have changed.
fn apply_formats(conn: &Connection, uid: &str, hlc: &Hlc, hash: i64, f: &Formats) -> Result<bool> {
    if fmt_hlc(conn, uid)?.is_some_and(|cur| cur >= *hlc) {
        return Ok(false);
    }
    set_fmt_hlc(conn, uid, hlc)?;
    let id: Option<i64> = conn
        .query_row(
            "SELECT id FROM items WHERE hash = ?1 AND kind = 'text'",
            [hash],
            |r| r.get(0),
        )
        .optional()?;
    let Some(id) = id else {
        return Ok(false);
    };
    if db::formats(conn, id)? == *f {
        return Ok(false);
    }
    db::set_formats(conn, id, f)?;
    Ok(true)
}

fn materialize(
    conn: &Connection,
    uid: &str,
    state: &ItemState,
    hash: i64,
    change: Change,
    content: Option<Content<'_>>,
    max_items: u32,
) -> Result<bool> {
    // `items.hash` is unique across texts and images.
    let row: Option<(i64, i64, bool)> = conn
        .query_row(
            "SELECT id, last_used_at, pinned FROM items WHERE hash = ?1",
            [hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if !state.is_live() {
        conn.execute("DELETE FROM sync_image_pending WHERE uid = ?1", [uid])?;
        return match row {
            Some((id, ..)) => db::delete(conn, id).map(|_| true),
            None => Ok(false),
        };
    }
    match row {
        Some((id, last_used, pinned)) => {
            let next_pinned = state.pinned.as_ref().map_or(pinned, |(_, p)| *p);
            let next_used = last_used.max(state.used_at);
            if next_pinned == pinned && next_used == last_used {
                return Ok(false);
            }
            conn.execute(
                "UPDATE items SET pinned = ?1, last_used_at = ?2 WHERE id = ?3",
                params![next_pinned, next_used, id],
            )?;
            Ok(true)
        }
        None => {
            // Only (re)insert on news: a resurrection or a newer use. A merely
            // repeated op for an item pruned locally stays pruned.
            let news = change.resurrected || change.used_changed;
            let text = match content {
                Some(Content::Text(text)) if news => text,
                Some(Content::Image { w, h, bytes }) if news => {
                    // Shown once its blob is downloaded (`insert_fetched`).
                    conn.execute(
                        "INSERT INTO sync_image_pending (uid, w, h, bytes) VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(uid) DO UPDATE SET w = excluded.w, h = excluded.h,
                             bytes = excluded.bytes",
                        params![uid, w, h, bytes],
                    )?;
                    return Ok(false);
                }
                _ => return Ok(false),
            };
            conn.execute(
                "INSERT INTO items (content, hash, created_at, last_used_at, pinned, char_count)
                 VALUES (?1, ?2, ?3, ?3, ?4, ?5)",
                params![
                    text,
                    hash,
                    state.used_at,
                    state.is_pinned(),
                    text.chars().count() as i64
                ],
            )?;
            db::prune(conn, max_items)?;
            Ok(true)
        }
    }
}

// ---------------------------------------------------------------- image blobs

/// A remote image waiting for its blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingImage {
    pub uid: String,
    pub w: u32,
    pub h: u32,
    pub bytes: i64,
}

/// Remote images to download now (still live, not backing off), newest first.
pub fn pending_images(conn: &Connection, limit: usize, now: i64) -> Result<Vec<PendingImage>> {
    conn.prepare(
        "SELECT p.uid, p.w, p.h, p.bytes FROM sync_image_pending p
         JOIN sync_items s ON s.uid = p.uid AND s.live = 1
         WHERE p.next_at <= ?2
         ORDER BY p.tries, s.used_at DESC LIMIT ?1",
    )?
    .query_map(params![limit as i64, now], |r| {
        Ok(PendingImage {
            uid: r.get(0)?,
            w: r.get(1)?,
            h: r.get(2)?,
            bytes: r.get(3)?,
        })
    })?
    .collect()
}

/// The blob was not there (yet): try again later, up to `MAX_FETCH_TRIES`.
pub fn pending_failed(conn: &Connection, uid: &str, now: i64) -> Result<()> {
    let tries: i64 = conn
        .query_row(
            "SELECT tries FROM sync_image_pending WHERE uid = ?1",
            [uid],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let wait = (FETCH_RETRY_MS << tries.clamp(0, 20)).min(FETCH_RETRY_MAX_MS);
    conn.execute(
        "UPDATE sync_image_pending SET tries = tries + 1, next_at = ?2 WHERE uid = ?1",
        params![uid, now + wait],
    )?;
    conn.execute(
        "DELETE FROM sync_image_pending WHERE uid = ?1 AND tries >= ?2",
        params![uid, MAX_FETCH_TRIES],
    )?;
    Ok(())
}

/// Give up on a remote image (unreadable or tampered blob).
pub fn drop_pending(conn: &Connection, uid: &str) -> Result<()> {
    conn.execute("DELETE FROM sync_image_pending WHERE uid = ?1", [uid])?;
    Ok(())
}

/// A downloaded image's files are written: add its history row (merge state
/// decides pin and last use). Returns false if it is no longer wanted (deleted
/// meanwhile) or already in the history; the caller then lets the files go.
pub fn insert_fetched(
    conn: &Connection,
    uid: &str,
    w: u32,
    h: u32,
    png_bytes: i64,
    max_items: u32,
) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let pending: bool = tx.query_row(
        "SELECT COUNT(*) > 0 FROM sync_image_pending WHERE uid = ?1",
        [uid],
        |r| r.get(0),
    )?;
    tx.execute("DELETE FROM sync_image_pending WHERE uid = ?1", [uid])?;
    let state = load_state(&tx, uid)?.map(|(s, _)| s).unwrap_or_default();
    let Some(hash) = crate::images::hash_of_key(uid) else {
        return Ok(false);
    };
    let exists: bool = tx.query_row(
        "SELECT COUNT(*) > 0 FROM items WHERE hash = ?1",
        [hash],
        |r| r.get(0),
    )?;
    if !pending || !state.is_live() || exists {
        tx.commit()?;
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO items (content, hash, created_at, last_used_at, pinned, char_count,
                            kind, image_key, width, height, bytes)
         VALUES ('', ?1, ?2, ?2, ?3, 0, 'image', ?4, ?5, ?6, ?7)",
        params![hash, state.used_at, state.is_pinned(), uid, w, h, png_bytes],
    )?;
    db::prune(&tx, max_items)?;
    tx.commit()?;
    Ok(true)
}

/// Local images whose blob is still to upload.
pub fn blob_uploads(conn: &Connection, limit: usize) -> Result<Vec<String>> {
    conn.prepare("SELECT uid FROM sync_blob_upload LIMIT ?1")?
        .query_map([limit as i64], |r| r.get(0))?
        .collect()
}

/// The blob is on Drive. `owned`: this device created it (and may delete it later).
pub fn blob_uploaded(conn: &Connection, uid: &str, blob: &str, owned: bool) -> Result<()> {
    conn.execute("DELETE FROM sync_blob_upload WHERE uid = ?1", [uid])?;
    if owned {
        conn.execute(
            "INSERT OR REPLACE INTO sync_blob_owned (blob, uid) VALUES (?1, ?2)",
            params![blob, uid],
        )?;
    }
    Ok(())
}

/// Nothing to upload any more (the image is gone, or too large).
pub fn drop_upload(conn: &Connection, uid: &str) -> Result<()> {
    conn.execute("DELETE FROM sync_blob_upload WHERE uid = ?1", [uid])?;
    Ok(())
}

/// Blobs this device uploaded whose item is deleted everywhere (tombstoned):
/// nothing refers to them any more. `(uid, blob)`.
pub fn dead_owned_blobs(conn: &Connection) -> Result<Vec<(String, String)>> {
    conn.prepare(
        "SELECT o.uid, o.blob FROM sync_blob_owned o
         LEFT JOIN sync_items s ON s.uid = o.uid
         WHERE COALESCE(s.live, 0) = 0",
    )?
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
    .collect()
}

pub fn forget_owned(conn: &Connection, blob: &str) -> Result<()> {
    conn.execute("DELETE FROM sync_blob_owned WHERE blob = ?1", [blob])?;
    Ok(())
}

// ---------------------------------------------------------------- outbox & cursors

pub fn seen(conn: &Connection, device: &str) -> Result<u64> {
    Ok(conn
        .query_row(
            "SELECT seq FROM sync_seen WHERE device = ?1",
            [device],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0) as u64)
}

pub fn set_seen(conn: &Connection, device: &str, seq: u64) -> Result<()> {
    conn.execute(
        "INSERT INTO sync_seen (device, seq) VALUES (?1, ?2)
         ON CONFLICT(device) DO UPDATE SET seq = max(seq, excluded.seq)",
        params![device, seq as i64],
    )?;
    Ok(())
}

pub fn pushed(conn: &Connection, transport: &str) -> Result<u64> {
    meta_u64(conn, &format!("pushed.{transport}"))
}

pub fn set_pushed(conn: &Connection, transport: &str, seq: u64) -> Result<()> {
    set_meta(conn, &format!("pushed.{transport}"), &seq.to_string())
}

pub fn checkpoint(conn: &Connection, transport: &str) -> Result<Option<String>> {
    meta(conn, &format!("ckpt.{transport}"))
}

pub fn set_checkpoint(conn: &Connection, transport: &str, value: &str) -> Result<()> {
    set_meta(conn, &format!("ckpt.{transport}"), value)
}

/// Highest seq ever removed from the outbox.
pub fn trimmed(conn: &Connection) -> Result<u64> {
    meta_u64(conn, "trimmed")
}

pub fn outbox_head(conn: &Connection) -> Result<u64> {
    let max: Option<i64> = conn.query_row("SELECT max(seq) FROM sync_outbox", [], |r| r.get(0))?;
    Ok(max.map_or(0, |v| v as u64))
}

pub fn outbox_len(conn: &Connection) -> Result<u64> {
    conn.query_row("SELECT count(*) FROM sync_outbox", [], |r| {
        r.get::<_, i64>(0)
    })
    .map(|n| n as u64)
}

/// Pending ops after `after`, up to roughly `max_bytes` of JSON (at least one).
pub fn outbox_after(conn: &Connection, after: u64, max_bytes: usize) -> Result<Vec<(u64, Op)>> {
    let mut stmt =
        conn.prepare("SELECT seq, op FROM sync_outbox WHERE seq > ?1 ORDER BY seq LIMIT 200")?;
    let mut rows = stmt.query([after as i64])?;
    let mut out = Vec::new();
    let mut bytes = 0;
    while let Some(r) = rows.next()? {
        let json: String = r.get(1)?;
        if !out.is_empty() && bytes + json.len() > max_bytes {
            break;
        }
        bytes += json.len();
        if let Ok(op) = serde_json::from_str(&json) {
            out.push((r.get::<_, i64>(0)? as u64, op));
        }
    }
    Ok(out)
}

/// Drop ops every active transport has pushed.
pub fn trim_outbox(conn: &Connection, upto: u64) -> Result<()> {
    if upto <= trimmed(conn)? {
        return Ok(());
    }
    conn.execute("DELETE FROM sync_outbox WHERE seq <= ?1", [upto as i64])?;
    set_meta(conn, "trimmed", &upto.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{list, open_in_memory, save, toggle_pin, Saved};

    fn conn() -> Connection {
        let c = open_in_memory().unwrap();
        set_emitting(&c, true).unwrap();
        c
    }

    fn drain(c: &Connection) -> Vec<Op> {
        outbox_after(c, 0, usize::MAX)
            .unwrap()
            .into_iter()
            .map(|(_, op)| op)
            .collect()
    }

    fn previews(c: &Connection) -> Vec<(String, bool)> {
        list(c, "", 100)
            .unwrap()
            .into_iter()
            .map(|i| (i.preview, i.pinned))
            .collect()
    }

    fn row(s: Saved) -> i64 {
        match s {
            Saved::Inserted(id) | Saved::Bumped(id) => id,
        }
    }

    #[test]
    fn local_changes_reach_other_replica() {
        let a = conn();
        let b = conn();
        let x = row(save(&a, "from a", 10).unwrap());
        record_add(&a, "from a", 10).unwrap();
        save(&a, "second", 11).unwrap();
        record_add(&a, "second", 11).unwrap();
        toggle_pin(&a, x).unwrap();
        record_pin(&a, x, true).unwrap();

        for op in drain(&a) {
            apply_remote(&b, &op, 100).unwrap();
        }
        assert_eq!(previews(&b), previews(&a));

        // Delete on b propagates back to a.
        let bx = list(&b, "from a", 10).unwrap()[0].id;
        trim_outbox(&b, outbox_head(&b).unwrap()).unwrap();
        record_delete(&b, bx).unwrap();
        db::delete(&b, bx).unwrap();
        for op in drain(&b) {
            assert!(apply_remote(&a, &op, 100).unwrap());
        }
        assert_eq!(previews(&a), [("second".to_string(), false)]);
    }

    #[test]
    fn not_emitting_records_nothing_and_reconcile_catches_up() {
        let c = open_in_memory().unwrap();
        let id = row(save(&c, "offline", 1).unwrap());
        toggle_pin(&c, id).unwrap();
        assert!(!record_add(&c, "offline", 1).unwrap());
        assert_eq!(outbox_len(&c).unwrap(), 0);

        set_emitting(&c, true).unwrap();
        assert_eq!(reconcile(&c).unwrap(), 2); // add + pin
        assert_eq!(reconcile(&c).unwrap(), 0, "second run is a no-op");
        let b = conn();
        for op in drain(&c) {
            apply_remote(&b, &op, 100).unwrap();
        }
        assert_eq!(previews(&b), [("offline".to_string(), true)]);
    }

    #[test]
    fn remote_respects_prune_and_large_texts_stay_local() {
        let a = conn();
        let b = conn();
        for i in 0..20 {
            let t = format!("item {i}");
            save(&a, &t, i).unwrap();
            record_add(&a, &t, i).unwrap();
        }
        let big = "x".repeat(SYNC_MAX_TEXT_BYTES + 1);
        save(&a, &big, 100).unwrap();
        assert!(!record_add(&a, &big, 100).unwrap());

        for op in drain(&a) {
            apply_remote(&b, &op, 10).unwrap();
        }
        let items = list(&b, "", 100).unwrap();
        assert_eq!(items.len(), 10);
        assert_eq!(items[0].preview, "item 19");
        // Replaying the same ops doesn't bring pruned items back.
        for op in drain(&a) {
            apply_remote(&b, &op, 10).unwrap();
        }
        assert_eq!(list(&b, "", 100).unwrap().len(), 10);
    }

    #[test]
    fn snapshot_recreates_state_including_tombstones() {
        let a = conn();
        let x = row(save(&a, "keep", 1).unwrap());
        record_add(&a, "keep", 1).unwrap();
        toggle_pin(&a, x).unwrap();
        record_pin(&a, x, true).unwrap();
        let y = row(save(&a, "gone", 2).unwrap());
        record_add(&a, "gone", 2).unwrap();

        // b has seen "gone" earlier.
        let b = conn();
        for op in drain(&a) {
            apply_remote(&b, &op, 100).unwrap();
        }
        record_delete(&a, y).unwrap();
        db::delete(&a, y).unwrap();
        trim_outbox(&a, outbox_head(&a).unwrap()).unwrap();
        assert_eq!(outbox_len(&a).unwrap(), 0);

        // keep: add + pin; gone: delete + the pin register the delete reset.
        assert_eq!(queue_snapshot(&a).unwrap(), 4);
        for op in drain(&a) {
            apply_remote(&b, &op, 100).unwrap();
        }
        assert_eq!(previews(&b), [("keep".to_string(), true)]);
    }

    #[test]
    fn group_change_resets_state() {
        let c = conn();
        set_group(&c, "g1").unwrap();
        save(&c, "t", 1).unwrap();
        record_add(&c, "t", 1).unwrap();
        set_seen(&c, "other", 5).unwrap();
        assert!(!set_group(&c, "g1").unwrap());
        assert!(set_group(&c, "g2").unwrap());
        assert_eq!(outbox_len(&c).unwrap(), 0);
        assert_eq!(seen(&c, "other").unwrap(), 0);
        assert_eq!(list(&c, "", 10).unwrap().len(), 1, "history kept");
        // Device seq never restarts (AUTOINCREMENT), so peers' dedupe stays valid.
        record_add(&c, "t", 2).unwrap();
        assert!(outbox_head(&c).unwrap() >= 2);
    }

    // ------------------------------------------------------------ images

    const KEY: &str = "00112233445566778899aabbccddeeff";

    fn image_conn() -> Connection {
        let c = conn();
        set_emitting_images(&c, true).unwrap();
        c
    }

    fn save_img(c: &Connection, key: &str, bytes: i64, now: i64) -> i64 {
        row(db::save_image(
            c,
            &db::NewImage {
                key,
                hash: crate::images::hash_of_key(key).unwrap(),
                width: 64,
                height: 32,
                bytes,
            },
            now,
        )
        .unwrap())
    }

    fn uploads(c: &Connection) -> Vec<String> {
        blob_uploads(c, 100).unwrap()
    }

    #[test]
    fn images_are_recorded_only_with_image_sync_on() {
        let c = conn();
        let id = save_img(&c, KEY, 1_000, 1);
        assert!(!record_add_image(&c, KEY, 1).unwrap(), "image sync off");
        assert_eq!(reconcile(&c).unwrap(), 0);
        assert!(!record_pin(&c, id, true).unwrap());
        assert_eq!(outbox_len(&c).unwrap(), 0);

        set_emitting_images(&c, true).unwrap();
        assert_eq!(reconcile(&c).unwrap(), 1, "existing image catches up");
        let ops = drain(&c);
        assert!(
            matches!(&ops[0].kind, OpKind::AddImage { id, w: 64, h: 32, bytes: 1_000, .. } if id == KEY),
            "{ops:?}"
        );
        assert_eq!(uploads(&c), [KEY]);

        // Once in the merge state, pins / deletes keep syncing even with image sync off.
        set_emitting_images(&c, false).unwrap();
        assert!(record_pin(&c, id, true).unwrap());
        assert!(record_delete(&c, id).unwrap());
    }

    #[test]
    fn oversized_images_stay_local() {
        let c = image_conn();
        let big = "ffeeddccbbaa99887766554433221100";
        let id = save_img(&c, big, SYNC_MAX_IMAGE_BYTES as i64 + 1, 1);
        assert!(!record_add_image(&c, big, 1).unwrap());
        assert!(!record_pin(&c, id, true).unwrap());
        assert_eq!(reconcile(&c).unwrap(), 0);
        assert_eq!(outbox_len(&c).unwrap(), 0);
        assert!(uploads(&c).is_empty());
        // Exactly at the limit is fine.
        save_img(&c, KEY, SYNC_MAX_IMAGE_BYTES as i64, 2);
        assert!(record_add_image(&c, KEY, 2).unwrap());
    }

    #[test]
    fn remote_image_waits_for_its_blob() {
        let a = image_conn();
        let a_id = save_img(&a, KEY, 1_000, 10);
        record_add_image(&a, KEY, 10).unwrap();
        toggle_pin(&a, a_id).unwrap();
        record_pin(&a, a_id, true).unwrap();

        let b = image_conn();
        for op in drain(&a) {
            assert!(!apply_remote(&b, &op, 100).unwrap(), "nothing visible yet");
        }
        assert!(list(&b, "", 10).unwrap().is_empty());
        let p = pending_images(&b, 10, 0).unwrap();
        assert_eq!(
            p,
            [PendingImage {
                uid: KEY.into(),
                w: 64,
                h: 32,
                bytes: 1_000
            }]
        );
        // Not there yet: backs off.
        pending_failed(&b, KEY, 1_000).unwrap();
        assert!(pending_images(&b, 10, 1_000).unwrap().is_empty());
        assert_eq!(pending_images(&b, 10, 11_000).unwrap().len(), 1);
        // A snapshot from B still carries the image it has not downloaded yet.
        assert_eq!(queue_snapshot(&b).unwrap(), 2);
        assert!(drain(&b)
            .iter()
            .any(|op| matches!(op.kind, OpKind::AddImage { .. })));

        // Downloaded: the row appears with the merged pin and use time.
        assert!(insert_fetched(&b, KEY, 64, 32, 999, 100).unwrap());
        let items = list(&b, "", 10).unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].pinned);
        assert_eq!(items[0].last_used_at, 10);
        assert_eq!(items[0].image.as_ref().unwrap().bytes, 999);
        assert!(pending_images(&b, 10, i64::MAX).unwrap().is_empty());
        assert!(
            !insert_fetched(&b, KEY, 64, 32, 999, 100).unwrap(),
            "not twice"
        );

        // A delete removes the row; and a pending one is forgotten.
        trim_outbox(&a, outbox_head(&a).unwrap()).unwrap();
        record_delete(&a, a_id).unwrap();
        for op in drain(&a) {
            assert!(apply_remote(&b, &op, 100).unwrap());
        }
        assert!(list(&b, "", 10).unwrap().is_empty());
    }

    #[test]
    fn deleted_before_download_is_never_shown() {
        let a = image_conn();
        let a_id = save_img(&a, KEY, 1_000, 10);
        record_add_image(&a, KEY, 10).unwrap();
        record_delete(&a, a_id).unwrap();
        let b = image_conn();
        let ops = drain(&a);
        apply_remote(&b, &ops[0], 100).unwrap();
        assert_eq!(pending_images(&b, 10, 0).unwrap().len(), 1);
        apply_remote(&b, &ops[1], 100).unwrap();
        assert!(pending_images(&b, 10, 0).unwrap().is_empty());
        assert!(!insert_fetched(&b, KEY, 64, 32, 1_000, 100).unwrap());
        assert!(list(&b, "", 10).unwrap().is_empty());
    }

    #[test]
    fn only_dead_owned_blobs_are_collected() {
        let c = image_conn();
        let id = save_img(&c, KEY, 1_000, 1);
        record_add_image(&c, KEY, 1).unwrap();
        blob_uploaded(&c, KEY, "blob-a", true).unwrap();
        assert!(uploads(&c).is_empty());
        // Re-using an image whose blob this device owns does not upload again.
        record_add_image(&c, KEY, 2).unwrap();
        assert!(uploads(&c).is_empty());
        assert!(dead_owned_blobs(&c).unwrap().is_empty(), "still live");
        record_delete(&c, id).unwrap();
        assert_eq!(
            dead_owned_blobs(&c).unwrap(),
            [(KEY.to_string(), "blob-a".to_string())]
        );
        forget_owned(&c, "blob-a").unwrap();
        assert!(dead_owned_blobs(&c).unwrap().is_empty());
        // Blobs uploaded by someone else are never ours to delete.
        blob_uploaded(&c, "k2", "blob-b", false).unwrap();
        assert!(dead_owned_blobs(&c).unwrap().is_empty());
        // A new group starts clean.
        set_group(&c, "g-new").unwrap();
        assert!(pending_images(&c, 10, i64::MAX).unwrap().is_empty());
    }

    #[test]
    fn drive_reset_requeues_this_devices_state() {
        let c = image_conn();
        set_group(&c, "g1").unwrap();
        let other = "ffeeddccbbaa99887766554433221100";
        save(&c, "text", 1).unwrap();
        record_add(&c, "text", 1).unwrap();
        save_img(&c, KEY, 1_000, 2);
        record_add_image(&c, KEY, 2).unwrap();
        blob_uploaded(&c, KEY, "blob-a", true).unwrap();
        // An image from another device still waiting for its blob.
        let remote = image_conn();
        save_img(&remote, other, 500, 3);
        record_add_image(&remote, other, 3).unwrap();
        for op in drain(&remote) {
            apply_remote(&c, &op, 100).unwrap();
        }
        assert_eq!(pending_images(&c, 10, i64::MAX).unwrap().len(), 1);
        set_checkpoint(&c, "gdrive", "{\"token\":\"42\"}").unwrap();
        set_checkpoint(&c, "relay", "7").unwrap();
        trim_outbox(&c, outbox_head(&c).unwrap()).unwrap();

        let (first, last) = reset_drive_state(&c, "gdrive").unwrap().expect("snapshot");
        assert_eq!(
            checkpoint(&c, "gdrive").unwrap(),
            None,
            "page token forgotten"
        );
        assert_eq!(checkpoint(&c, "relay").unwrap().as_deref(), Some("7"));
        assert!(dead_owned_blobs(&c).unwrap().is_empty());
        let owned: i64 = c
            .query_row("SELECT COUNT(*) FROM sync_blob_owned", [], |r| r.get(0))
            .unwrap();
        assert_eq!(owned, 0, "the blobs are gone from Drive");
        assert!(pending_images(&c, 10, i64::MAX).unwrap().is_empty());
        assert_eq!(uploads(&c), [KEY], "its own image goes up again");
        // The snapshot holds the whole state, but not the image nobody can upload.
        let ops = outbox_after(&c, first - 1, usize::MAX).unwrap();
        assert_eq!(ops.last().unwrap().0, last);
        let kinds: Vec<_> = ops.iter().map(|(_, op)| &op.kind).collect();
        assert!(kinds
            .iter()
            .any(|k| matches!(k, OpKind::Add { text, .. } if text == "text")));
        assert!(kinds
            .iter()
            .any(|k| matches!(k, OpKind::AddImage { id, .. } if id == KEY)));
        assert!(!kinds
            .iter()
            .any(|k| matches!(k, OpKind::AddImage { id, .. } if id == other)));

        // Sync off: only the bookkeeping is reset.
        set_emitting(&c, false).unwrap();
        assert_eq!(reset_drive_state(&c, "gdrive").unwrap(), None);
    }

    // ---------------------------------------------------------------- formats

    fn rich(html: &str) -> Formats {
        Formats::new(Some(html.as_bytes().to_vec()), Some(b"{\\rtf1 x}".to_vec()))
    }

    fn formats_of(c: &Connection, text: &str) -> Option<Formats> {
        let id = list(c, "", 100)
            .unwrap()
            .into_iter()
            .find(|i| i.preview == text)?
            .id;
        Some(db::formats(c, id).unwrap())
    }

    fn capture(c: &Connection, text: &str, f: &Formats, now: i64) {
        db::save_rich(c, text, f, now).unwrap();
        record_add(c, text, now).unwrap();
    }

    fn add_fmt(op: &Op) -> Option<&Formats> {
        match &op.kind {
            OpKind::Add { fmt, .. } => fmt.as_ref(),
            _ => None,
        }
    }

    #[test]
    fn formats_sync_with_their_text() {
        let a = conn();
        let b = conn();
        capture(&a, "styled", &rich("<b>styled</b>"), 10);
        capture(&a, "plain", &Formats::default(), 11);
        let ops = drain(&a);
        assert_eq!(add_fmt(&ops[0]), Some(&rich("<b>styled</b>")));
        assert_eq!(
            add_fmt(&ops[1]),
            Some(&Formats::default()),
            "explicitly plain"
        );
        for op in &ops {
            apply_remote(&b, op, 100).unwrap();
        }
        assert_eq!(formats_of(&b, "styled"), Some(rich("<b>styled</b>")));
        assert!(list(&b, "", 10)
            .unwrap()
            .iter()
            .any(|i| i.preview == "styled" && i.rich));
        assert_eq!(formats_of(&b, "plain"), Some(Formats::default()));

        // Re-copied on b with other formatting: a takes the newer formats.
        trim_outbox(&a, outbox_head(&a).unwrap()).unwrap();
        capture(&b, "styled", &rich("<i>styled</i>"), 20);
        for op in drain(&b) {
            apply_remote(&a, &op, 100).unwrap();
        }
        assert_eq!(formats_of(&a, "styled"), Some(rich("<i>styled</i>")));
        // A paste on a re-sends its (same) formats.
        record_add(&a, "styled", 30).unwrap();
        assert_eq!(add_fmt(&drain(&a)[0]), Some(&rich("<i>styled</i>")));
    }

    #[test]
    fn formats_converge_in_any_order_and_old_devices_keep_them() {
        let src = conn();
        capture(&src, "t", &rich("<b>1</b>"), 1);
        capture(&src, "t", &rich("<b>2</b>"), 2);
        let mut ops = drain(&src);
        // A device before 0.1.7 copies the same text later: no `fmt` at all.
        let mut old = ops[1].clone();
        old.hlc.wall += 100;
        if let OpKind::Add { fmt, used, .. } = &mut old.kind {
            *fmt = None;
            *used += 100;
        }
        ops.push(old);
        let orders: [[usize; 3]; 6] = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        for order in orders {
            let r = conn();
            for i in order {
                apply_remote(&r, &ops[i], 100).unwrap();
                apply_remote(&r, &ops[i], 100).unwrap();
            }
            assert_eq!(formats_of(&r, "t"), Some(rich("<b>2</b>")), "{order:?}");
            assert_eq!(list(&r, "", 10).unwrap()[0].last_used_at, 102);
        }
    }

    #[test]
    fn large_formats_stay_local_and_text_syncs_alone() {
        let a = conn();
        let b = conn();
        // b already knows the text with some formatting.
        capture(&b, "big table", &rich("<table>old</table>"), 1);
        for op in drain(&b) {
            apply_remote(&a, &op, 100).unwrap();
        }
        let html = format!("<table>{}</table>", "x".repeat(SYNC_MAX_TEXT_BYTES));
        capture(&a, "big table", &rich(&html), 5);
        let ops = drain(&a);
        let add = ops.last().unwrap();
        assert_eq!(add_fmt(add), None, "over the limit together: text only");
        apply_remote(&b, add, 100).unwrap();
        assert_eq!(list(&b, "", 10).unwrap()[0].last_used_at, 5);
        assert_eq!(
            formats_of(&b, "big table"),
            Some(rich("<table>old</table>"))
        );
        // Locally the formats are kept in full.
        assert_eq!(formats_of(&a, "big table"), Some(rich(&html)));
        // Exactly at the limit, they travel.
        let t = "fits";
        let fits = Formats::new(Some(vec![b'a'; SYNC_MAX_TEXT_BYTES - t.len()]), None);
        capture(&a, t, &fits, 6);
        assert_eq!(add_fmt(drain(&a).last().unwrap()), Some(&fits));
    }

    #[test]
    fn snapshot_carries_formats_with_their_clock() {
        let a = conn();
        capture(&a, "doc", &rich("<h1>doc</h1>"), 1);
        // A newer plain Add from an old device moves the live register past the formats'.
        let mut old = drain(&a)[0].clone();
        old.hlc.wall += 50;
        if let OpKind::Add { fmt, .. } = &mut old.kind {
            *fmt = None;
        }
        apply_remote(&a, &old, 100).unwrap();
        capture(&a, "same", &rich("<p>same</p>"), 2);
        trim_outbox(&a, outbox_head(&a).unwrap()).unwrap();

        queue_snapshot(&a).unwrap();
        let snap = drain(&a);
        let doc_adds: Vec<&Op> = snap
            .iter()
            .filter(|o| matches!(&o.kind, OpKind::Add { text, .. } if text == "doc"))
            .collect();
        assert_eq!(doc_adds.len(), 2, "live Add + the formats' own (older) Add");
        assert_eq!(add_fmt(doc_adds[0]), None);
        assert_eq!(add_fmt(doc_adds[1]), Some(&rich("<h1>doc</h1>")));
        assert!(doc_adds[1].hlc < doc_adds[0].hlc);
        let same: Vec<&Op> = snap
            .iter()
            .filter(|o| matches!(&o.kind, OpKind::Add { text, .. } if text == "same"))
            .collect();
        assert_eq!(same.len(), 1);
        assert_eq!(add_fmt(same[0]), Some(&rich("<p>same</p>")));

        let b = conn();
        for op in &snap {
            apply_remote(&b, op, 100).unwrap();
        }
        assert_eq!(formats_of(&b, "doc"), Some(rich("<h1>doc</h1>")));
        assert_eq!(formats_of(&b, "same"), Some(rich("<p>same</p>")));
        assert_eq!(previews(&b).len(), 2);
    }
}
