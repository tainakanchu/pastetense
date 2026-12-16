//! Sync bookkeeping in the local SQLite file: per-item merge state, outbox of
//! local ops, per-device dedupe cursors, and small key/value metadata.
//!
//! Only text items take part. Image items (`items.kind = 'image'`) are local
//! only: no op is ever recorded for them and remote ops never match them.

use rusqlite::{params, Connection, OptionalExtension};

use super::op::{item_id, Change, Clock, Hlc, ItemState, Op, OpKind};
use crate::db;

/// Larger texts stay local-only (keeps relay messages well below 1 MiB).
pub const SYNC_MAX_TEXT_BYTES: usize = 128 * 1024;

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
"#;

type Result<T> = rusqlite::Result<T>;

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
         DELETE FROM sync_meta WHERE key LIKE 'pushed.%' OR key LIKE 'ckpt.%' OR key = 'trimmed';",
    )?;
    set_meta(&tx, "group_id", group)?;
    tx.commit()?;
    Ok(true)
}

/// Whether local changes are being recorded as ops.
pub fn is_emitting(conn: &Connection) -> Result<bool> {
    Ok(meta(conn, "emit")?.as_deref() == Some("1"))
}

pub fn set_emitting(conn: &Connection, on: bool) -> Result<()> {
    set_meta(conn, "emit", if on { "1" } else { "0" })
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
    push_outbox(&tx, &op)?;
    tx.commit()?;
    Ok(true)
}

/// A text was captured or used again (paste). Returns true if an op was queued.
pub fn record_add(conn: &Connection, text: &str, used_at: i64) -> Result<bool> {
    if text.len() > SYNC_MAX_TEXT_BYTES {
        return Ok(false);
    }
    let kind = OpKind::Add {
        id: item_id(text),
        text: text.to_string(),
        used: used_at,
    };
    record(conn, kind, db::hash_text(text))
}

fn row_uid(conn: &Connection, row_id: i64) -> Result<Option<(String, i64)>> {
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT content, hash FROM items WHERE id = ?1 AND kind = 'text'",
            [row_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row
        .filter(|(text, _)| text.len() <= SYNC_MAX_TEXT_BYTES)
        .map(|(text, hash)| (item_id(&text), hash)))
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
        .prepare("SELECT id FROM items WHERE pinned = 0 AND kind = 'text'")?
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
        let text: Option<String> = match (state.is_live(), hash) {
            (true, Some(h)) => tx
                .query_row(
                    "SELECT content FROM items WHERE hash = ?1 AND kind = 'text'",
                    [h],
                    |r| r.get(0),
                )
                .optional()?,
            _ => None,
        };
        for op in state.to_ops(&uid, text.as_deref()) {
            push_outbox(&tx, &op)?;
            n += 1;
        }
    }
    tx.commit()?;
    Ok(n)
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
    let text = match &op.kind {
        OpKind::Add { text, .. } => {
            hash = Some(db::hash_text(text));
            Some(text.as_str())
        }
        _ => None,
    };
    let change = state.apply(op);
    save_state(&tx, op.id(), &state, hash)?;
    let changed = match hash {
        Some(h) => materialize(&tx, &state, h, change, text, max_items)?,
        None => false,
    };
    tx.commit()?;
    Ok(changed)
}

fn materialize(
    conn: &Connection,
    state: &ItemState,
    hash: i64,
    change: Change,
    text: Option<&str>,
    max_items: u32,
) -> Result<bool> {
    let row: Option<(i64, i64, bool)> = conn
        .query_row(
            "SELECT id, last_used_at, pinned FROM items WHERE hash = ?1 AND kind = 'text'",
            [hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if !state.is_live() {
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
            let Some(text) = text.filter(|_| change.resurrected || change.used_changed) else {
                return Ok(false);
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
}
