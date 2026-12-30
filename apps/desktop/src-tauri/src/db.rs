//! SQLite storage: history items (+ FTS5 trigram index) and key/value settings.

use std::path::Path;

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::apps::App;
use crate::atrest::{apply_key, HistoryKey};
use crate::formats::{Formats, KIND_HTML, KIND_RTF};
use crate::sync::SyncMode;

/// Texts larger than this (in bytes) are not stored.
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;
/// Number of characters sent to the UI for each row.
const PREVIEW_CHARS: i64 = 300;
/// FTS5 trigram needs at least 3 characters per term; shorter terms use LIKE.
const MIN_FTS_CHARS: usize = 3;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: i64,
    /// Empty for images.
    pub preview: String,
    pub created_at: i64,
    pub last_used_at: i64,
    pub pinned: bool,
    /// 0 for images.
    pub char_count: i64,
    pub content_type: ContentType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageInfo>,
    /// A text item with formatting (HTML / RTF) kept next to its text.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub rich: bool,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ContentType {
    Text,
    Image,
}

/// What the list shows for an image item. The full image is only read when pasting.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImageInfo {
    pub width: u32,
    pub height: u32,
    /// Size of the stored PNG.
    pub bytes: i64,
    pub thumb_url: String,
}

/// A stored image (see `crate::images`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewImage<'a> {
    pub key: &'a str,
    pub hash: i64,
    pub width: u32,
    pub height: u32,
    pub bytes: i64,
}

/// What `paste_item` writes back to the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// The text and the formatting kept with it (empty for plain copies).
    Text {
        text: String,
        formats: Formats,
    },
    Image {
        key: String,
    },
}

/// Why a clipboard copy was deliberately not recorded (see `lib/api.ts`).
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HoleReason {
    /// The source app marked the copy as concealed / transient / auto-generated.
    Concealed,
    /// Text larger than `MAX_TEXT_BYTES`, or an image over `images::MAX_SIDE` /
    /// `images::MAX_RGBA_BYTES`.
    TooLarge,
    /// Whitespace-only text.
    Blank,
    /// Copied in an app on the user's "do not record" list; never read.
    /// The app itself is not stored with the hole.
    Excluded,
}

impl HoleReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Concealed => "concealed",
            Self::TooLarge => "too_large",
            Self::Blank => "blank",
            Self::Excluded => "excluded",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "concealed" => Some(Self::Concealed),
            "too_large" => Some(Self::TooLarge),
            "blank" => Some(Self::Blank),
            "excluded" => Some(Self::Excluded),
            _ => None,
        }
    }
}

/// A copy that was not recorded. Carries no content, hash or length: only when and why.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Hole {
    pub id: String,
    pub at: i64,
    pub reason: HoleReason,
    /// Only while its secret is held in memory (`crate::hold`); never stored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_until: Option<i64>,
}

/// One row of the history list: `{"kind": "item", ...}` or `{"kind": "hole", ...}`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    Item(Item),
    Hole(Hole),
}

/// At most this many holes are kept (they are also cut with history retention).
pub const MAX_HOLES: u32 = 100;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub hotkey: String,
    pub max_items: u32,
    /// Read-only for the UI, like `paused_until` (see `pause`).
    pub paused: bool,
    /// When a timed pause ends (epoch ms).
    #[serde(default)]
    pub paused_until: Option<i64>,
    pub launch_at_login: bool,
    pub sync_mode: SyncMode,
    pub sync_relay_url: String,
    /// Keep concealed copies in memory for a while so they can be pasted (off by default).
    pub secret_hold: bool,
    pub secret_hold_secs: u32,
    /// Record image copies too (default on).
    pub record_images: bool,
    /// The user closed the "allow pastetense in Privacy & Security" banner
    /// (re-shown from Settings).
    #[serde(default)]
    pub ax_hint_dismissed: bool,
    /// Put the previous clipboard back after pasting from the panel (off by default).
    #[serde(default)]
    pub restore_clipboard: bool,
    /// Apps whose copies are never read nor recorded (holes `excluded`).
    #[serde(default)]
    pub excluded_apps: Vec<App>,
    /// Sync images too (Drive only; off by default).
    #[serde(default)]
    pub sync_images: bool,
    /// Look for a new version about once a day (on by default).
    #[serde(default = "default_true")]
    pub check_updates: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: "CmdOrCtrl+Shift+V".into(),
            max_items: 1000,
            paused: false,
            paused_until: None,
            launch_at_login: false,
            sync_mode: SyncMode::Off,
            sync_relay_url: String::new(),
            secret_hold: false,
            secret_hold_secs: crate::hold::DEFAULT_SECS,
            record_images: true,
            ax_hint_dismissed: false,
            restore_clipboard: false,
            excluded_apps: Vec::new(),
            sync_images: false,
            check_updates: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    Inserted(i64),
    Bumped(i64),
}

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS items (
    id           INTEGER PRIMARY KEY,
    content      TEXT    NOT NULL,
    hash         INTEGER NOT NULL UNIQUE,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER NOT NULL,
    pinned       INTEGER NOT NULL DEFAULT 0,
    char_count   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS items_order ON items(pinned DESC, last_used_at DESC);

-- External-content FTS table: stores only the trigram index, not a second copy of the text.
CREATE VIRTUAL TABLE IF NOT EXISTS items_fts USING fts5(
    content, content='items', content_rowid='id', tokenize='trigram'
);
CREATE TRIGGER IF NOT EXISTS items_ai AFTER INSERT ON items BEGIN
    INSERT INTO items_fts(rowid, content) VALUES (new.id, new.content);
END;
CREATE TRIGGER IF NOT EXISTS items_ad AFTER DELETE ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, content) VALUES ('delete', old.id, old.content);
END;
-- Only re-index when the text itself changes (not on last_used_at / pinned updates).
CREATE TRIGGER IF NOT EXISTS items_au AFTER UPDATE OF content ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, content) VALUES ('delete', old.id, old.content);
    INSERT INTO items_fts(rowid, content) VALUES (new.id, new.content);
END;

-- Copies deliberately not recorded ("holes"). Local only, never synced.
-- Stores ONLY when and why: never the content, a hash, its length or the source app.
CREATE TABLE IF NOT EXISTS skipped_events (
    id     TEXT    PRIMARY KEY,
    at     INTEGER NOT NULL,
    reason TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS skipped_events_at ON skipped_events(at DESC);

CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#;

/// Opens the encrypted history (SQLCipher; see `crate::atrest`). The key is
/// applied and checked before anything else touches the file.
pub fn open(path: &Path, key: &HistoryKey) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    apply_key(&conn, key)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    init(conn)
}

/// A history that only lives in memory (tests, and runs without a usable keychain).
pub fn open_memory() -> rusqlite::Result<Connection> {
    init(Connection::open_in_memory()?)
}

#[cfg(test)]
pub fn open_in_memory() -> rusqlite::Result<Connection> {
    open_memory()
}

/// Unencrypted file database: a plaintext history whose encryption failed
/// (kept as 0.1.0 used it until the next start retries, see `atrest`), and
/// tests that scan the files for content.
pub fn open_unencrypted(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    init(conn)
}

fn init(conn: Connection) -> rusqlite::Result<Connection> {
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    // Keep the page cache small (KiB when negative); the data set is tiny.
    conn.pragma_update(None, "cache_size", -512)?;
    // Temporary tables / sort spills never reach the disk unencrypted.
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.execute_batch(SCHEMA)?;
    conn.execute_batch(crate::sync::store::SCHEMA)?;
    migrate(&conn)?;
    Ok(conn)
}

/// Image columns (added after v0.1 shipped text-only), and the trash table
/// that tells `ImageStore::sweep` which files lost their row.
fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    let has_kind: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM pragma_table_info('items') WHERE name = 'kind'",
        [],
        |r| r.get(0),
    )?;
    if !has_kind {
        conn.execute_batch(
            "BEGIN;
             ALTER TABLE items ADD COLUMN kind TEXT NOT NULL DEFAULT 'text';
             ALTER TABLE items ADD COLUMN image_key TEXT;
             ALTER TABLE items ADD COLUMN width INTEGER;
             ALTER TABLE items ADD COLUMN height INTEGER;
             ALTER TABLE items ADD COLUMN bytes INTEGER;
             COMMIT;",
        )?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS image_trash (key TEXT PRIMARY KEY);
         CREATE TRIGGER IF NOT EXISTS items_image_ad AFTER DELETE ON items
         WHEN old.image_key IS NOT NULL BEGIN
             INSERT OR IGNORE INTO image_trash (key) VALUES (old.image_key);
         END;",
    )?;
    // 0.1.7: formatting kept with text items (none for items stored before).
    conn.execute_batch(FORMATS_SCHEMA)?;
    crate::sync::store::migrate(conn)
}

/// HTML / RTF of text items (see `crate::formats`), in the same encrypted
/// file as the text. Removed with their item.
const FORMATS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS item_formats (
    item_id INTEGER NOT NULL,
    kind    TEXT    NOT NULL,
    data    BLOB    NOT NULL,
    PRIMARY KEY (item_id, kind)
);
CREATE TRIGGER IF NOT EXISTS items_formats_ad AFTER DELETE ON items BEGIN
    DELETE FROM item_formats WHERE item_id = old.id;
END;";

/// Stable 64-bit FNV-1a hash (std's hasher is not guaranteed stable across releases).
pub fn hash_text(text: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h as i64
}

/// Store a captured plain-text copy (see `save_rich`).
#[cfg(test)]
pub fn save(conn: &Connection, text: &str, now: i64) -> rusqlite::Result<Saved> {
    save_rich(conn, text, &Formats::default(), now)
}

/// Store a captured text with its formatting, or bump `last_used_at` if the
/// same text already exists. The text alone is the item's identity: a re-copy
/// with other (or no) formatting keeps the item and replaces its formats with
/// the newest copy's.
pub fn save_rich(
    conn: &Connection,
    text: &str,
    formats: &Formats,
    now: i64,
) -> rusqlite::Result<Saved> {
    let saved = save_text(conn, text, now)?;
    let (Saved::Inserted(id) | Saved::Bumped(id)) = saved;
    set_formats(conn, id, formats)?;
    Ok(saved)
}

fn save_text(conn: &Connection, text: &str, now: i64) -> rusqlite::Result<Saved> {
    let hash = hash_text(text);
    let bumped: Option<i64> = conn
        .query_row(
            "UPDATE items SET last_used_at = ?1 WHERE hash = ?2 RETURNING id",
            params![now, hash],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = bumped {
        return Ok(Saved::Bumped(id));
    }
    conn.execute(
        "INSERT INTO items (content, hash, created_at, last_used_at, pinned, char_count)
         VALUES (?1, ?2, ?3, ?3, 0, ?4)",
        params![text, hash, now, text.chars().count() as i64],
    )?;
    Ok(Saved::Inserted(conn.last_insert_rowid()))
}

/// Replaces the formats kept with text item `id` (empty: none).
pub fn set_formats(conn: &Connection, id: i64, formats: &Formats) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM item_formats WHERE item_id = ?1", [id])?;
    for (kind, data) in formats.parts() {
        conn.execute(
            "INSERT INTO item_formats (item_id, kind, data) VALUES (?1, ?2, ?3)",
            params![id, kind, data],
        )?;
    }
    Ok(())
}

/// The formats kept with item `id` (empty if none).
pub fn formats(conn: &Connection, id: i64) -> rusqlite::Result<Formats> {
    let mut stmt = conn.prepare("SELECT kind, data FROM item_formats WHERE item_id = ?1")?;
    let rows = stmt.query_map([id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
    })?;
    let mut f = Formats::default();
    for row in rows {
        match row? {
            (k, data) if k == KIND_HTML => f.html = Some(data),
            (k, data) if k == KIND_RTF => f.rtf = Some(data),
            _ => {}
        }
    }
    Ok(f)
}

/// Bump an image that is already stored (same pixels). Returns its row id.
pub fn bump_image(conn: &Connection, hash: i64, now: i64) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "UPDATE items SET last_used_at = ?1 WHERE hash = ?2 AND kind = 'image' RETURNING id",
        params![now, hash],
        |r| r.get(0),
    )
    .optional()
}

/// Store an image item (files are already written), or bump it if it exists.
pub fn save_image(conn: &Connection, img: &NewImage<'_>, now: i64) -> rusqlite::Result<Saved> {
    if let Some(id) = bump_image(conn, img.hash, now)? {
        return Ok(Saved::Bumped(id));
    }
    conn.execute(
        "INSERT INTO items (content, hash, created_at, last_used_at, pinned, char_count,
                            kind, image_key, width, height, bytes)
         VALUES ('', ?1, ?2, ?2, 0, 0, 'image', ?3, ?4, ?5, ?6)",
        params![img.hash, now, img.key, img.width, img.height, img.bytes],
    )?;
    Ok(Saved::Inserted(conn.last_insert_rowid()))
}

/// Lets `ImageStore::sweep` remove the files of `key` unless a row still uses them
/// (image files written for a row that was not inserted after all).
pub fn trash_image_key(conn: &Connection, key: &str) -> rusqlite::Result<()> {
    conn.execute("INSERT OR IGNORE INTO image_trash (key) VALUES (?1)", [key])?;
    Ok(())
}

/// Delete unpinned items beyond `max` (most recently used are kept), then prune
/// holes with the same retention. Returns the number of deleted items.
pub fn prune(conn: &Connection, max: u32) -> rusqlite::Result<usize> {
    let n = conn.execute(
        "DELETE FROM items WHERE pinned = 0 AND id NOT IN (
             SELECT id FROM items WHERE pinned = 0 ORDER BY last_used_at DESC, id DESC LIMIT ?1
         )",
        params![max],
    )?;
    prune_holes(conn, max)?;
    Ok(n)
}

/// Record a hole. The id is random so it says nothing about the copy either.
pub fn record_hole(conn: &Connection, reason: HoleReason, at: i64) -> rusqlite::Result<Hole> {
    let mut raw = [0u8; 8];
    getrandom::fill(&mut raw).map_err(|e| {
        rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::other(e.to_string())))
    })?;
    let hole = Hole {
        id: hex::encode(raw),
        at,
        reason,
        held_until: None,
    };
    conn.execute(
        "INSERT INTO skipped_events (id, at, reason) VALUES (?1, ?2, ?3)",
        params![hole.id, hole.at, reason.as_str()],
    )?;
    Ok(hole)
}

/// Keep at most `MAX_HOLES` holes, and once history is full (`max_items` unpinned
/// items) drop holes older than the oldest unpinned item: holes never outlive
/// the history around them.
pub fn prune_holes(conn: &Connection, max_items: u32) -> rusqlite::Result<usize> {
    let mut n = conn.execute(
        "DELETE FROM skipped_events WHERE id NOT IN (
             SELECT id FROM skipped_events ORDER BY at DESC, id DESC LIMIT ?1
         )",
        [MAX_HOLES],
    )?;
    let (count, oldest): (i64, Option<i64>) = conn.query_row(
        "SELECT COUNT(*), MIN(last_used_at) FROM items WHERE pinned = 0",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if let Some(oldest) = oldest.filter(|_| count >= i64::from(max_items)) {
        n += conn.execute("DELETE FROM skipped_events WHERE at < ?1", [oldest])?;
    }
    Ok(n)
}

fn holes(conn: &Connection, limit: u32) -> rusqlite::Result<Vec<Hole>> {
    let mut stmt = conn
        .prepare("SELECT id, at, reason FROM skipped_events ORDER BY at DESC, id DESC LIMIT ?1")?;
    let rows = stmt.query_map([limit.min(10_000)], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, at, reason) = row?;
        if let Some(reason) = HoleReason::parse(&reason) {
            out.push(Hole {
                id,
                at,
                reason,
                held_until: None,
            });
        }
    }
    Ok(out)
}

/// The history list as the UI shows it.
///
/// - empty query: pinned items first, then unpinned items and holes merged
///   newest first (`last_used_at` / `at`); `limit` caps the total.
/// - otherwise: matching text items only (holes and images are never search results).
pub fn list_entries(conn: &Connection, query: &str, limit: u32) -> rusqlite::Result<Vec<Entry>> {
    let items = list(conn, query, limit)?;
    if !query.trim().is_empty() {
        return Ok(items.into_iter().map(Entry::Item).collect());
    }
    let limit = limit.min(10_000) as usize;
    let split = items.iter().take_while(|i| i.pinned).count();
    let mut items = items.into_iter();
    let mut out: Vec<Entry> = items.by_ref().take(split).map(Entry::Item).collect();
    let mut rest = items.peekable();
    let mut holes = holes(conn, limit as u32)?.into_iter().peekable();
    while out.len() < limit {
        let take_hole = match (rest.peek(), holes.peek()) {
            (Some(i), Some(h)) => h.at > i.last_used_at,
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (None, None) => break,
        };
        out.push(if take_hole {
            Entry::Hole(holes.next().expect("peeked"))
        } else {
            Entry::Item(rest.next().expect("peeked"))
        });
    }
    Ok(out)
}

fn escape_like(term: &str) -> String {
    let mut out = String::with_capacity(term.len() + 2);
    out.push('%');
    for c in term.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// List items, pinned first, then most recently used. Whitespace-separated terms are ANDed.
pub fn list(conn: &Connection, query: &str, limit: u32) -> rusqlite::Result<Vec<Item>> {
    let mut fts_terms = Vec::new();
    let mut like_terms = Vec::new();
    for term in query.split_whitespace() {
        if term.chars().count() >= MIN_FTS_CHARS {
            fts_terms.push(format!("\"{}\"", term.replace('"', "\"\"")));
        } else {
            like_terms.push(escape_like(term));
        }
    }

    let mut sql = format!(
        "SELECT items.id, substr(items.content, 1, {PREVIEW_CHARS}), items.created_at,
                items.last_used_at, items.pinned, items.char_count,
                items.kind, items.image_key, items.width, items.height, items.bytes,
                EXISTS (SELECT 1 FROM item_formats f WHERE f.item_id = items.id)
         FROM items"
    );
    let mut args: Vec<String> = Vec::new();
    if fts_terms.is_empty() {
        sql.push_str(" WHERE 1");
    } else {
        sql.push_str(" JOIN items_fts ON items_fts.rowid = items.id WHERE items_fts MATCH ?");
        args.push(fts_terms.join(" AND "));
    }
    if !(fts_terms.is_empty() && like_terms.is_empty()) {
        sql.push_str(" AND items.kind = 'text'");
    }
    for like in like_terms {
        sql.push_str(" AND items.content LIKE ? ESCAPE '\\'");
        args.push(like);
    }
    sql.push_str(" ORDER BY items.pinned DESC, items.last_used_at DESC, items.id DESC LIMIT ");
    sql.push_str(&limit.min(10_000).to_string());

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(args.iter()), |r| {
        let kind: String = r.get(6)?;
        let key: Option<String> = r.get(7)?;
        let image = match (kind.as_str(), key) {
            ("image", Some(key)) => Some(ImageInfo {
                width: r.get::<_, Option<u32>>(8)?.unwrap_or(0),
                height: r.get::<_, Option<u32>>(9)?.unwrap_or(0),
                bytes: r.get::<_, Option<i64>>(10)?.unwrap_or(0),
                thumb_url: crate::images::thumb_url(&key),
            }),
            _ => None,
        };
        Ok(Item {
            id: r.get(0)?,
            preview: r.get(1)?,
            created_at: r.get(2)?,
            last_used_at: r.get(3)?,
            pinned: r.get(4)?,
            char_count: r.get(5)?,
            content_type: if image.is_some() {
                ContentType::Image
            } else {
                ContentType::Text
            },
            rich: image.is_none() && r.get::<_, bool>(11)?,
            image,
        })
    })?;
    rows.collect()
}

/// Full text of a text item (`None` for images and missing rows).
pub fn content(conn: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT content FROM items WHERE id = ?1 AND kind = 'text'",
        [id],
        |r| r.get(0),
    )
    .optional()
}

/// What pasting item `id` puts on the clipboard.
pub fn payload(conn: &Connection, id: i64) -> rusqlite::Result<Option<Payload>> {
    let row: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT kind, content, image_key FROM items WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(match row {
        None => None,
        Some((kind, _, Some(key))) if kind == "image" => Some(Payload::Image { key }),
        Some((_, text, _)) => Some(Payload::Text {
            text,
            formats: formats(conn, id)?,
        }),
    })
}

pub fn touch(conn: &Connection, id: i64, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE items SET last_used_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    Ok(())
}

/// Toggle pin; returns the new pinned state.
pub fn toggle_pin(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "UPDATE items SET pinned = 1 - pinned WHERE id = ?1 RETURNING pinned",
        [id],
        |r| r.get(0),
    )
}

pub fn delete(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM items WHERE id = ?1", [id])?;
    Ok(())
}

/// Clear history: unpinned items and all holes. Returns the number of deleted items.
pub fn clear_unpinned(conn: &Connection) -> rusqlite::Result<usize> {
    let n = conn.execute("DELETE FROM items WHERE pinned = 0", [])?;
    conn.execute("DELETE FROM skipped_events", [])?;
    Ok(n)
}

pub fn load_settings(conn: &Connection) -> rusqlite::Result<Settings> {
    let mut s = Settings::default();
    let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (k, v) = row?;
        match k.as_str() {
            "hotkey" => s.hotkey = v,
            "max_items" => s.max_items = v.parse().unwrap_or(s.max_items),
            "paused" => s.paused = v == "1",
            "paused_until" => s.paused_until = v.parse().ok(),
            "launch_at_login" => s.launch_at_login = v == "1",
            "sync_mode" => s.sync_mode = SyncMode::parse(&v),
            "sync_relay_url" => s.sync_relay_url = v,
            "secret_hold" => s.secret_hold = v == "1",
            "secret_hold_secs" => {
                s.secret_hold_secs = v.parse().unwrap_or(s.secret_hold_secs);
            }
            "record_images" => s.record_images = v == "1",
            "ax_hint_dismissed" => s.ax_hint_dismissed = v == "1",
            "restore_clipboard" => s.restore_clipboard = v == "1",
            "excluded_apps" => s.excluded_apps = serde_json::from_str(&v).unwrap_or_default(),
            "sync_images" => s.sync_images = v == "1",
            "check_updates" => s.check_updates = v == "1",
            _ => {}
        }
    }
    Ok(s)
}

/// Everything but the pause (`save_pause`).
pub fn save_settings(conn: &Connection, s: &Settings) -> rusqlite::Result<()> {
    let flag = |b: bool| if b { "1" } else { "0" }.to_string();
    let pairs = [
        ("hotkey", s.hotkey.clone()),
        ("max_items", s.max_items.to_string()),
        ("launch_at_login", flag(s.launch_at_login)),
        ("sync_mode", s.sync_mode.as_str().to_string()),
        ("sync_relay_url", s.sync_relay_url.clone()),
        ("secret_hold", flag(s.secret_hold)),
        ("secret_hold_secs", s.secret_hold_secs.to_string()),
        ("record_images", flag(s.record_images)),
        ("ax_hint_dismissed", flag(s.ax_hint_dismissed)),
        ("restore_clipboard", flag(s.restore_clipboard)),
        ("sync_images", flag(s.sync_images)),
        ("check_updates", flag(s.check_updates)),
        (
            "excluded_apps",
            serde_json::to_string(&s.excluded_apps).unwrap_or_else(|_| "[]".into()),
        ),
    ];
    let mut stmt = conn.prepare(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )?;
    for (k, v) in pairs {
        stmt.execute(params![k, v])?;
    }
    Ok(())
}

pub fn save_pause(conn: &Connection, paused: bool, until: Option<i64>) -> rusqlite::Result<()> {
    // One statement: both or neither.
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ('paused', ?1), ('paused_until', ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![
            if paused { "1" } else { "0" },
            until.map(|ms| ms.to_string()).unwrap_or_default()
        ],
    )?;
    Ok(())
}

/// A message for the UI to show once (e.g. the history was reset because its
/// key was gone). Kept in the database so it survives a quit before the panel opens.
pub fn set_notice(conn: &Connection, text: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ('notice', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [text],
    )?;
    Ok(())
}

/// Returns the pending notice and forgets it.
pub fn take_notice(conn: &Connection) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "DELETE FROM settings WHERE key = 'notice' RETURNING value",
        [],
        |r| r.get(0),
    )
    .optional()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atrest::tests::test_key;

    fn ids(items: &[Item]) -> Vec<i64> {
        items.iter().map(|i| i.id).collect()
    }

    fn id_of(s: Saved) -> i64 {
        match s {
            Saved::Inserted(id) | Saved::Bumped(id) => id,
        }
    }

    #[test]
    fn duplicate_bumps_last_used() {
        let c = open_in_memory().unwrap();
        let a = save(&c, "hello", 1).unwrap();
        assert!(matches!(a, Saved::Inserted(_)));
        save(&c, "world", 2).unwrap();
        let again = save(&c, "hello", 3).unwrap();
        assert_eq!(again, Saved::Bumped(id_of(a)));

        let items = list(&c, "", 100).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].preview, "hello");
        assert_eq!(items[0].last_used_at, 3);
        assert_eq!(items[0].created_at, 1);
    }

    #[test]
    fn prune_keeps_pinned_and_recent() {
        let c = open_in_memory().unwrap();
        let first = id_of(save(&c, "pinned-old", 1).unwrap());
        assert!(toggle_pin(&c, first).unwrap());
        for i in 0..10 {
            save(&c, &format!("item {i}"), 10 + i).unwrap();
        }
        let deleted = prune(&c, 3).unwrap();
        assert_eq!(deleted, 7);
        let items = list(&c, "", 100).unwrap();
        let previews: Vec<_> = items.iter().map(|i| i.preview.as_str()).collect();
        assert_eq!(previews, ["pinned-old", "item 9", "item 8", "item 7"]);
        // FTS index stays consistent after deletes.
        assert!(list(&c, "item 2", 100).unwrap().is_empty());
    }

    #[test]
    fn clear_unpinned_keeps_pins() {
        let c = open_in_memory().unwrap();
        let p = id_of(save(&c, "keep me", 1).unwrap());
        toggle_pin(&c, p).unwrap();
        save(&c, "drop me", 2).unwrap();
        assert_eq!(clear_unpinned(&c).unwrap(), 1);
        assert_eq!(ids(&list(&c, "", 10).unwrap()), [p]);
    }

    #[test]
    fn search_fts_and_japanese() {
        let c = open_in_memory().unwrap();
        let a = id_of(save(&c, "The Quick Brown Fox", 1).unwrap());
        let b = id_of(save(&c, "東京都渋谷区の会議室を予約", 2).unwrap());
        let d = id_of(save(&c, "大阪の会議メモ", 3).unwrap());

        assert_eq!(
            ids(&list(&c, "quick", 10).unwrap()),
            [a],
            "case-insensitive substring"
        );
        assert_eq!(ids(&list(&c, "渋谷区", 10).unwrap()), [b]);
        assert_eq!(
            ids(&list(&c, "会議", 10).unwrap()),
            [d, b],
            "2-char falls back to LIKE"
        );
        assert_eq!(ids(&list(&c, "会議室", 10).unwrap()), [b]);
        assert_eq!(
            ids(&list(&c, "大阪 会議", 10).unwrap()),
            [d],
            "terms are ANDed"
        );
        assert!(list(&c, "zzz", 10).unwrap().is_empty());
    }

    #[test]
    fn search_short_and_special_chars() {
        let c = open_in_memory().unwrap();
        let a = id_of(save(&c, "100% done", 1).unwrap());
        let b = id_of(save(&c, "a_b", 2).unwrap());
        save(&c, "abc", 3).unwrap();
        assert_eq!(
            ids(&list(&c, "%", 10).unwrap()),
            [a],
            "LIKE wildcard is escaped"
        );
        assert_eq!(ids(&list(&c, "_", 10).unwrap()), [b]);
        assert_eq!(
            ids(&list(&c, "a\"b", 10).unwrap()),
            Vec::<i64>::new(),
            "quotes are safe in MATCH"
        );
    }

    #[test]
    fn pinned_sorted_first_and_toggle() {
        let c = open_in_memory().unwrap();
        let a = id_of(save(&c, "old", 1).unwrap());
        let b = id_of(save(&c, "new", 2).unwrap());
        assert_eq!(ids(&list(&c, "", 10).unwrap()), [b, a]);
        assert!(toggle_pin(&c, a).unwrap());
        assert_eq!(ids(&list(&c, "", 10).unwrap()), [a, b]);
        assert!(!toggle_pin(&c, a).unwrap());
        assert_eq!(ids(&list(&c, "", 10).unwrap()), [b, a]);
    }

    #[test]
    fn content_preview_and_delete() {
        let c = open_in_memory().unwrap();
        let long = "あ".repeat(1000);
        let id = id_of(save(&c, &long, 1).unwrap());
        let item = &list(&c, "", 1).unwrap()[0];
        assert_eq!(item.char_count, 1000);
        assert_eq!(item.preview.chars().count(), PREVIEW_CHARS as usize);
        assert_eq!(content(&c, id).unwrap().as_deref(), Some(long.as_str()));
        delete(&c, id).unwrap();
        assert_eq!(content(&c, id).unwrap(), None);
    }

    #[test]
    fn settings_roundtrip() {
        let c = open_in_memory().unwrap();
        assert_eq!(load_settings(&c).unwrap(), Settings::default());
        let s = Settings {
            hotkey: "Alt+Space".into(),
            max_items: 50,
            paused: false,
            paused_until: None,
            launch_at_login: true,
            sync_mode: SyncMode::GdriveRelay,
            sync_relay_url: "wss://r.example".into(),
            secret_hold: true,
            secret_hold_secs: 30,
            record_images: false,
            ax_hint_dismissed: true,
            restore_clipboard: true,
            excluded_apps: vec![
                App {
                    id: "com.agilebits.onepassword7".into(),
                    name: "1Password 7".into(),
                },
                App {
                    id: "KeePass.exe".into(),
                    name: "KeePass「パスワード」".into(),
                },
            ],
            sync_images: true,
            check_updates: false,
        };
        save_settings(&c, &s).unwrap();
        assert_eq!(load_settings(&c).unwrap(), s);
        // Unreadable stored list: empty, not an error.
        c.execute(
            "UPDATE settings SET value = 'not json' WHERE key = 'excluded_apps'",
            [],
        )
        .unwrap();
        assert!(load_settings(&c).unwrap().excluded_apps.is_empty());
        // A database from before the setting: on.
        c.execute("DELETE FROM settings WHERE key = 'check_updates'", [])
            .unwrap();
        assert!(load_settings(&c).unwrap().check_updates);
        // So is JSON from a frontend that does not know it.
        let mut json = serde_json::to_value(&s).unwrap();
        json.as_object_mut().unwrap().remove("checkUpdates");
        assert!(
            serde_json::from_value::<Settings>(json)
                .unwrap()
                .check_updates
        );
    }

    #[test]
    fn the_pause_is_stored_on_its_own() {
        let c = open_in_memory().unwrap();
        let stored = || {
            let s = load_settings(&c).unwrap();
            (s.paused, s.paused_until)
        };
        // Stored before timed pauses existed.
        c.execute(
            "INSERT INTO settings (key, value) VALUES ('paused', '1')",
            [],
        )
        .unwrap();
        assert_eq!(stored(), (true, None));
        for (paused, until) in [(true, Some(1_700_000_000_000)), (true, None), (false, None)] {
            save_pause(&c, paused, until).unwrap();
            assert_eq!(stored(), (paused, until));
        }
        // Saving the settings leaves it alone.
        save_pause(&c, true, Some(7)).unwrap();
        save_settings(&c, &Settings::default()).unwrap();
        assert_eq!(stored(), (true, Some(7)));
    }

    fn kinds(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| match e {
                Entry::Item(i) => format!("i:{}", i.preview),
                Entry::Hole(h) => format!("h:{}", h.reason.as_str()),
            })
            .collect()
    }

    #[test]
    fn holes_store_only_time_and_reason() {
        let c = open_in_memory().unwrap();
        let cols: Vec<String> = c
            .prepare("SELECT name FROM pragma_table_info('skipped_events') ORDER BY cid")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(cols, ["id", "at", "reason"]);

        for (i, reason) in [
            HoleReason::Concealed,
            HoleReason::TooLarge,
            HoleReason::Blank,
            HoleReason::Excluded,
        ]
        .into_iter()
        .enumerate()
        {
            let h = record_hole(&c, reason, 10 + i as i64).unwrap();
            assert_eq!(h.reason, reason);
            assert_eq!(h.id.len(), 16);
        }
        let stored: Vec<(i64, String)> = c
            .prepare("SELECT at, reason FROM skipped_events ORDER BY at")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            stored,
            [
                (10, "concealed".to_string()),
                (11, "too_large".to_string()),
                (12, "blank".to_string()),
                (13, "excluded".to_string())
            ]
        );
    }

    #[test]
    fn entries_merge_pinned_then_by_time() {
        let c = open_in_memory().unwrap();
        let p = id_of(save(&c, "pinned", 1).unwrap());
        toggle_pin(&c, p).unwrap();
        save(&c, "a", 10).unwrap();
        record_hole(&c, HoleReason::Blank, 15).unwrap();
        save(&c, "b", 20).unwrap();
        record_hole(&c, HoleReason::Concealed, 30).unwrap();
        record_hole(&c, HoleReason::TooLarge, 5).unwrap();

        let all = list_entries(&c, "", 100).unwrap();
        assert_eq!(
            kinds(&all),
            [
                "i:pinned",
                "h:concealed",
                "i:b",
                "h:blank",
                "i:a",
                "h:too_large"
            ]
        );
        assert_eq!(
            kinds(&list_entries(&c, "", 3).unwrap()),
            ["i:pinned", "h:concealed", "i:b"]
        );
        // Searching returns items only.
        assert_eq!(kinds(&list_entries(&c, "a", 100).unwrap()), ["i:a"]);
        assert_eq!(
            kinds(&list_entries(&c, "pinned", 100).unwrap()),
            ["i:pinned"]
        );
    }

    #[test]
    fn entries_serialize_with_kind_tag() {
        let hole = Entry::Hole(Hole {
            id: "x".into(),
            at: 5,
            reason: HoleReason::TooLarge,
            held_until: None,
        });
        assert_eq!(
            serde_json::to_value(&hole).unwrap(),
            serde_json::json!({"kind": "hole", "id": "x", "at": 5, "reason": "too_large"})
        );
        let c = open_in_memory().unwrap();
        save(&c, "t", 7).unwrap();
        let v = serde_json::to_value(&list_entries(&c, "", 1).unwrap()[0]).unwrap();
        assert_eq!(v["kind"], "item");
        assert_eq!(v["lastUsedAt"], 7);
    }

    #[test]
    fn holes_pruned_by_count_and_retention() {
        let c = open_in_memory().unwrap();
        for i in 0..(MAX_HOLES as i64 + 20) {
            record_hole(&c, HoleReason::Blank, 1000 + i).unwrap();
        }
        prune_holes(&c, 1000).unwrap();
        let left = holes(&c, 10_000).unwrap();
        assert_eq!(left.len(), MAX_HOLES as usize);
        assert_eq!(left.last().unwrap().at, 1020, "oldest are dropped first");

        // History not full yet: old holes stay.
        save(&c, "x", 1050).unwrap();
        save(&c, "y", 1060).unwrap();
        prune_holes(&c, 3).unwrap();
        assert_eq!(holes(&c, 10_000).unwrap().len(), MAX_HOLES as usize);
        // History full: holes older than the oldest unpinned item go with it.
        save(&c, "z", 1070).unwrap();
        save(&c, "w", 1080).unwrap();
        prune(&c, 3).unwrap();
        let left = holes(&c, 10_000).unwrap();
        assert!(left.iter().all(|h| h.at >= 1060), "{left:?}");
        assert_eq!(left.len(), 60);
    }

    #[test]
    fn clear_removes_holes_too() {
        let c = open_in_memory().unwrap();
        let p = id_of(save(&c, "keep", 1).unwrap());
        toggle_pin(&c, p).unwrap();
        save(&c, "drop", 2).unwrap();
        record_hole(&c, HoleReason::Concealed, 3).unwrap();
        assert_eq!(clear_unpinned(&c).unwrap(), 1);
        assert_eq!(kinds(&list_entries(&c, "", 10).unwrap()), ["i:keep"]);
    }

    #[test]
    fn migrates_a_text_only_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.sqlite3");
        {
            // Schema as shipped before images.
            let c = Connection::open(&path).unwrap();
            apply_key(&c, &test_key()).unwrap();
            c.execute_batch(SCHEMA).unwrap();
            c.execute(
                "INSERT INTO items (content, hash, created_at, last_used_at, pinned, char_count)
                 VALUES ('old text', ?1, 1, 1, 0, 8)",
                [hash_text("old text")],
            )
            .unwrap();
        }
        let c = open(&path, &test_key()).unwrap();
        let items = list(&c, "", 10).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].content_type, ContentType::Text);
        assert_eq!(items[0].image, None);
        assert_eq!(list(&c, "old", 10).unwrap().len(), 1, "FTS still works");
        drop(c);
        // Opening again is a no-op.
        open(&path, &test_key()).unwrap();
    }

    #[test]
    fn migrates_a_database_without_formats() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v016.sqlite3");
        {
            // As 0.1.6 left it: images migrated, no formats table, no `fmt_hlc`.
            let c = Connection::open(&path).unwrap();
            apply_key(&c, &test_key()).unwrap();
            c.execute_batch(SCHEMA).unwrap();
            c.execute_batch(crate::sync::store::SCHEMA).unwrap();
            c.execute_batch(
                "ALTER TABLE items ADD COLUMN kind TEXT NOT NULL DEFAULT 'text';
                 ALTER TABLE items ADD COLUMN image_key TEXT;
                 ALTER TABLE items ADD COLUMN width INTEGER;
                 ALTER TABLE items ADD COLUMN height INTEGER;
                 ALTER TABLE items ADD COLUMN bytes INTEGER;",
            )
            .unwrap();
            c.execute(
                "INSERT INTO items (content, hash, created_at, last_used_at, pinned, char_count)
                 VALUES ('kept', ?1, 1, 1, 0, 4)",
                [hash_text("kept")],
            )
            .unwrap();
            c.execute("INSERT INTO sync_items (uid, hash) VALUES ('u', 1)", [])
                .unwrap();
        }
        let c = open(&path, &test_key()).unwrap();
        let items = list(&c, "", 10).unwrap();
        assert_eq!(items.len(), 1);
        assert!(!items[0].rich, "existing items have no formats");
        assert_eq!(
            payload(&c, items[0].id).unwrap(),
            Some(Payload::Text {
                text: "kept".into(),
                formats: Formats::default()
            })
        );
        let fmt_hlc: Option<String> = c
            .query_row("SELECT fmt_hlc FROM sync_items WHERE uid = 'u'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(fmt_hlc, None);
        let f = Formats::new(Some(b"<b>kept</b>".to_vec()), None);
        save_rich(&c, "kept", &f, 2).unwrap();
        assert_eq!(formats(&c, items[0].id).unwrap(), f);
        drop(c);
        let c = open(&path, &test_key()).unwrap();
        assert!(list(&c, "", 10).unwrap()[0].rich, "reopening keeps them");
    }

    #[test]
    fn formats_are_stored_encrypted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("enc.sqlite3");
        let marker = b"<b>FORMAT-MARKER-7Qx</b>";
        {
            let c = open(&path, &test_key()).unwrap();
            let f = Formats::new(
                Some(marker.to_vec()),
                Some(b"{\\rtf1 RTF-MARKER-7Qx}".to_vec()),
            );
            save_rich(&c, "visible", &f, 1).unwrap();
        }
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            for needle in [&marker[..], b"RTF-MARKER-7Qx"] {
                assert!(!bytes.windows(needle.len()).any(|w| w == needle));
            }
        }
    }

    #[test]
    fn image_items_serialize_with_content_type() {
        let c = open_in_memory().unwrap();
        save(&c, "t", 1).unwrap();
        let key = "00112233445566778899aabbccddeeff";
        let img = NewImage {
            key,
            hash: 42,
            width: 1280,
            height: 720,
            bytes: 245_000,
        };
        assert!(matches!(
            save_image(&c, &img, 2).unwrap(),
            Saved::Inserted(_)
        ));
        assert!(matches!(save_image(&c, &img, 3).unwrap(), Saved::Bumped(_)));
        let v = serde_json::to_value(list_entries(&c, "", 10).unwrap()).unwrap();
        assert_eq!(v[0]["kind"], "item");
        assert_eq!(v[0]["contentType"], "image");
        assert_eq!(v[0]["lastUsedAt"], 3);
        assert_eq!(v[0]["image"]["width"], 1280);
        assert_eq!(v[0]["image"]["height"], 720);
        assert_eq!(v[0]["image"]["bytes"], 245_000);
        let url = v[0]["image"]["thumbUrl"].as_str().unwrap();
        assert!(url.ends_with(&format!("/{key}.thumb.png")), "{url}");
        assert_eq!(v[1]["contentType"], "text");
        assert!(v[1].get("image").is_none());
        // Text search never returns images.
        assert_eq!(kinds(&list_entries(&c, "t", 10).unwrap()), ["i:t"]);
    }

    #[test]
    fn notice_is_taken_once() {
        let c = open_in_memory().unwrap();
        assert_eq!(take_notice(&c).unwrap(), None);
        set_notice(&c, "a").unwrap();
        set_notice(&c, "b").unwrap();
        assert_eq!(take_notice(&c).unwrap().as_deref(), Some("b"));
        assert_eq!(take_notice(&c).unwrap(), None);
        assert_eq!(load_settings(&c).unwrap(), Settings::default());
    }

    #[test]
    fn hash_is_stable() {
        assert_eq!(hash_text(""), 0xcbf2_9ce4_8422_2325_u64 as i64);
        assert_ne!(hash_text("a"), hash_text("b"));
    }
}
