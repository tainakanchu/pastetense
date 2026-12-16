//! Encryption at rest for the local history.
//!
//! - `history.sqlite3` is a SQLCipher 4 database (defaults: AES-256, HMAC-SHA512
//!   page authentication; the WAL is encrypted too). The key is a random raw
//!   256-bit key, so no passphrase KDF runs at startup.
//! - Image files are sealed with a key derived from the same key (see
//!   `images::ImageCipher`).
//! - The key lives in the OS keychain (macOS) / Credential Manager (Windows),
//!   account `history-db-key`. Linux builds are for development only and keep
//!   it in a plaintext file next to the database (`DEV_KEY_FILE`).
//!
//! Startup (`open_history`):
//! - no database yet: new key, new encrypted database;
//! - plaintext database (≤ 0.1.0): encrypted copy via `sqlcipher_export`, then
//!   swapped in and the plaintext wiped (`migrate_plaintext`, crash-safe);
//! - encrypted database without a usable key (keychain reset, other machine):
//!   the database and images are moved aside (never deleted), a new history
//!   starts and the UI shows `KEY_RESET_NOTICE` once;
//! - the keychain itself cannot be read: a history in memory for this run only,
//!   nothing on disk is touched;
//! - the migration fails (I/O error, a file held by another program): the
//!   plaintext database is kept and used as is for this run (with a notice),
//!   and the migration is retried at the next start.
//!
//! Windows: a file cannot be renamed or deleted while any handle to it is
//! open (SQLite's own handles do not allow it), and antivirus / the search
//! indexer may briefly hold a file that was just closed. Every connection is
//! closed before its files are touched, and renames / deletes go through
//! `rename_file` / `remove_file`, which retry such transient failures.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use hkdf::Hkdf;
use rusqlite::{Connection, ErrorCode};
use sha2::Sha256;
use zeroize::Zeroizing;

pub const DB_FILE: &str = "history.sqlite3";
pub const IMAGES_DIR: &str = "images";
/// Images of a run whose key could not be stored (removed at the next start).
pub const SESSION_IMAGES_DIR: &str = "images.session";
/// Keychain / Credential Manager account of the history key.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub const KEY_ACCOUNT: &str = "history-db-key";
/// Linux (development builds only): the key as hex, unprotected.
pub const DEV_KEY_FILE: &str = "history-key.dev-plaintext";

pub const KEY_RESET_NOTICE: &str = "履歴の鍵が見つからないため、新しい履歴を始めました";
pub const EPHEMERAL_NOTICE: &str =
    "キーチェーンから履歴の鍵を読み込めないため、今回の履歴は終了時に消えます";
pub const NOT_ENCRYPTED_NOTICE: &str =
    "履歴を暗号化できなかったため、今回は暗号化せずに使います。次回の起動時にもう一度試します";
pub const UNOPENED_NOTICE: &str =
    "履歴を開けなかったため、今回の履歴は終了時に消えます。次回の起動時にもう一度試します";

const PLAIN_HEADER: &[u8; 16] = b"SQLite format 3\0";
/// Encrypted copy being written during the migration.
const ENCRYPTING_SUFFIX: &str = ".encrypting";
/// The plaintext database between the swap and its wipe.
const PLAIN_BACKUP_SUFFIX: &str = ".plaintext-backup";
const KEY_LEN: usize = 32;

/// The 256-bit history key (wiped from memory when dropped).
pub struct HistoryKey(Zeroizing<[u8; KEY_LEN]>);

impl HistoryKey {
    pub fn generate() -> Result<Self, String> {
        let mut k = Zeroizing::new([0u8; KEY_LEN]);
        getrandom::fill(k.as_mut()).map_err(|e| e.to_string())?;
        Ok(Self(k))
    }

    fn from_hex(s: &str) -> Option<Self> {
        let bytes = Zeroizing::new(hex::decode(s.trim()).ok()?);
        let mut k = Zeroizing::new([0u8; KEY_LEN]);
        if bytes.len() != KEY_LEN {
            return None;
        }
        k.copy_from_slice(&bytes);
        Some(Self(k))
    }

    fn to_hex(&self) -> Zeroizing<String> {
        Zeroizing::new(hex::encode(self.0.as_ref()))
    }

    /// SQLCipher raw key syntax: `x'<64 hex>'` (skips the passphrase KDF).
    fn raw_key(&self) -> Zeroizing<String> {
        Zeroizing::new(format!("x'{}'", self.to_hex().as_str()))
    }

    /// HKDF-SHA256 subkey for `info`.
    pub fn derive(&self, info: &[u8]) -> Zeroizing<[u8; 32]> {
        let hk = Hkdf::<Sha256>::new(None, self.0.as_ref());
        let mut out = Zeroizing::new([0u8; 32]);
        hk.expand(info, out.as_mut())
            .expect("32 bytes is a valid HKDF length");
        out
    }
}

/// Keys the database right after it is opened and checks the key with a read.
/// A wrong key (or a file that is not a database) fails with `NotADatabase`.
pub fn apply_key(conn: &Connection, key: &HistoryKey) -> rusqlite::Result<()> {
    let pragma = Zeroizing::new(format!("PRAGMA key = \"{}\";", key.raw_key().as_str()));
    conn.execute_batch(&pragma)?;
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
        r.get::<_, i64>(0)
    })?;
    Ok(())
}

fn is_not_a_database(e: &rusqlite::Error) -> bool {
    e.sqlite_error_code() == Some(ErrorCode::NotADatabase)
}

// ---------------------------------------------------------------- key store

/// Where the history key is kept.
pub trait KeyStore {
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, value: &str) -> Result<(), String>;
}

/// macOS / Windows: the OS keychain. Linux (dev only): `DEV_KEY_FILE`.
pub struct OsKeyStore {
    #[cfg_attr(any(target_os = "macos", windows), allow(dead_code))]
    dev_file: PathBuf,
}

impl OsKeyStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            dev_file: dir.join(DEV_KEY_FILE),
        }
    }
}

#[cfg(any(target_os = "macos", windows))]
impl KeyStore for OsKeyStore {
    fn load(&self) -> Result<Option<String>, String> {
        crate::sync::crypto::keystore::load_secret(KEY_ACCOUNT)
    }

    fn save(&self, value: &str) -> Result<(), String> {
        crate::sync::crypto::keystore::save_secret(KEY_ACCOUNT, value).map(|_| ())
    }
}

/// Development builds only: the key sits unprotected next to the database, so
/// on Linux the encryption only exercises the code paths.
#[cfg(not(any(target_os = "macos", windows)))]
impl KeyStore for OsKeyStore {
    fn load(&self) -> Result<Option<String>, String> {
        match fs::read_to_string(&self.dev_file) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn save(&self, value: &str) -> Result<(), String> {
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = self.dev_file.with_extension("tmp");
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        f.write_all(value.as_bytes())
            .and_then(|_| f.sync_all())
            .and_then(|_| fs::rename(&tmp, &self.dev_file))
            .map_err(|e| e.to_string())
    }
}

// ---------------------------------------------------------------- open

pub struct Opened {
    pub conn: Connection,
    pub key: HistoryKey,
    /// Directory for image files.
    pub images_dir: PathBuf,
    /// The history only exists in memory (the keychain could not be read or written).
    pub ephemeral: bool,
    /// Shown once in the UI.
    pub notice: Option<&'static str>,
    /// Set when a plaintext database was migrated.
    pub migrated: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum FileState {
    Missing,
    Plaintext,
    /// Anything else: SQLCipher (no recognisable header) or garbage.
    Opaque,
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

fn file_state(db: &Path) -> std::io::Result<FileState> {
    let mut f = match File::open(db) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(FileState::Missing),
        Err(e) => return Err(e),
    };
    let mut head = [0u8; 16];
    let mut n = 0;
    while n < head.len() {
        match f.read(&mut head[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(match n {
        // SQLite may leave an empty file behind; there is nothing in it.
        0 => FileState::Missing,
        16 if &head == PLAIN_HEADER => FileState::Plaintext,
        _ => FileState::Opaque,
    })
}

/// Opens (creating, migrating or resetting as needed) the history in `dir`.
/// Only unexpected I/O errors fail; key problems never do.
pub fn open_history(dir: &Path, keys: &dyn KeyStore, now_ms: i64) -> Result<Opened, String> {
    let db = dir.join(DB_FILE);
    recover_interrupted(&db).map_err(|e| format!("history recovery: {e}"))?;

    let stored = match keys.load() {
        Ok(v) => v.and_then(|s| HistoryKey::from_hex(&s)),
        Err(e) => {
            eprintln!("pastetense: history key unavailable: {e}");
            return ephemeral(dir, EPHEMERAL_NOTICE);
        }
    };
    let state = file_state(&db).map_err(|e| e.to_string())?;
    if state == FileState::Missing {
        // An empty file (and whatever journal it had) holds nothing worth keeping.
        for p in [db.clone(), sibling(&db, "-wal"), sibling(&db, "-shm")] {
            wipe(&p);
        }
    }

    let (key, migrated, reset) = match (state, stored) {
        (FileState::Opaque, None) => (None, false, true),
        (FileState::Opaque, Some(key)) => match crate::db::open(&db, &key) {
            Ok(conn) => {
                return Ok(Opened {
                    conn,
                    key,
                    images_dir: dir.join(IMAGES_DIR),
                    ephemeral: false,
                    notice: None,
                    migrated: false,
                })
            }
            Err(e) if is_not_a_database(&e) => (None, false, true),
            Err(e) => return Err(e.to_string()),
        },
        (FileState::Plaintext, k) => (k, true, false),
        (FileState::Missing, k) => (k, false, false),
    };

    if reset {
        move_aside(dir, &db, now_ms).map_err(|e| format!("moving the old history aside: {e}"))?;
    }
    let key = match key {
        Some(k) => k,
        None => {
            let k = HistoryKey::generate()?;
            if let Err(e) = keys.save(&k.to_hex()) {
                eprintln!("pastetense: cannot store the history key: {e}");
                return ephemeral(dir, EPHEMERAL_NOTICE);
            }
            k
        }
    };
    if migrated {
        if let Err(e) = migrate_plaintext(&db, &key) {
            eprintln!("pastetense: encrypting the history: {e}");
            return keep_plaintext(dir, &db, key);
        }
    }
    let conn = crate::db::open(&db, &key).map_err(|e| e.to_string())?;
    // A previous run without the keychain may have left images behind.
    let _ = fs::remove_dir_all(dir.join(SESSION_IMAGES_DIR));
    Ok(Opened {
        conn,
        key,
        images_dir: dir.join(IMAGES_DIR),
        ephemeral: false,
        notice: reset.then_some(KEY_RESET_NOTICE),
        migrated,
    })
}

/// The keychain failed: keep this run's history in memory and leave every
/// file alone (a new key now would make the existing history unreadable).
fn ephemeral(dir: &Path, notice: &'static str) -> Result<Opened, String> {
    let images_dir = dir.join(SESSION_IMAGES_DIR);
    let _ = fs::remove_dir_all(&images_dir);
    Ok(Opened {
        conn: crate::db::open_memory().map_err(|e| e.to_string())?,
        key: HistoryKey::generate()?,
        images_dir,
        ephemeral: true,
        notice: Some(notice),
        migrated: false,
    })
}

/// The migration failed: undo what it left behind and use the plaintext
/// database as 0.1.0 did for this run; the next start tries again. The key is
/// already stored, so images are still sealed. If even that fails, the files
/// are left alone and this run's history stays in memory.
fn keep_plaintext(dir: &Path, db: &Path, key: HistoryKey) -> Result<Opened, String> {
    let opened =
        recover_interrupted(db)
            .map_err(|e| e.to_string())
            .and_then(|()| match file_state(db) {
                Ok(FileState::Plaintext) => {
                    crate::db::open_unencrypted(db).map_err(|e| e.to_string())
                }
                Ok(state) => Err(format!("unexpected history file ({state:?})")),
                Err(e) => Err(e.to_string()),
            });
    match opened {
        Ok(conn) => {
            let _ = fs::remove_dir_all(dir.join(SESSION_IMAGES_DIR));
            Ok(Opened {
                conn,
                key,
                images_dir: dir.join(IMAGES_DIR),
                ephemeral: false,
                notice: Some(NOT_ENCRYPTED_NOTICE),
                migrated: false,
            })
        }
        Err(e) => {
            eprintln!("pastetense: opening the plaintext history: {e}");
            ephemeral(dir, UNOPENED_NOTICE)
        }
    }
}

/// A database we cannot decrypt is renamed (with its WAL) and the images
/// directory with it; nothing is deleted.
fn move_aside(dir: &Path, db: &Path, now_ms: i64) -> std::io::Result<()> {
    let stamp = format!("unreadable-{now_ms}");
    let aside = dir.join(format!("history.{stamp}.sqlite3"));
    for suffix in ["-wal", "-shm"] {
        let from = sibling(db, suffix);
        if from.exists() {
            rename_file(&from, &sibling(&aside, suffix))?;
        }
    }
    rename_file(db, &aside)?;
    let images = dir.join(IMAGES_DIR);
    if images.exists() {
        let to = dir.join(format!("{IMAGES_DIR}.{stamp}"));
        retry_locked(|| fs::rename(&images, &to))?;
    }
    eprintln!(
        "pastetense: unreadable history moved to {}",
        aside.display()
    );
    sync_dir(dir);
    Ok(())
}

// ---------------------------------------------------------------- migration

/// Finishes or undoes a migration a crash interrupted:
/// - the encrypted copy is incomplete or unverified: removed (it is redone);
/// - the plaintext was renamed away but the copy not yet swapped in: put back;
/// - the copy was swapped in but the plaintext backup not yet wiped: wiped.
fn recover_interrupted(db: &Path) -> std::io::Result<()> {
    let tmp = sibling(db, ENCRYPTING_SUFFIX);
    for p in [sibling(&tmp, "-journal"), tmp] {
        match remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    let backup = sibling(db, PLAIN_BACKUP_SUFFIX);
    if backup.exists() {
        if db.exists() {
            wipe(&backup);
        } else {
            rename_file(&backup, db)?;
        }
        if let Some(dir) = db.parent() {
            sync_dir(dir);
        }
    }
    Ok(())
}

/// Plaintext → SQLCipher, crash-safe at every step (see `recover_interrupted`):
/// export to `<db>.encrypting`, fsync and verify it, wipe the plaintext WAL,
/// rename the plaintext to `<db>.plaintext-backup`, rename the copy over
/// `<db>`, then overwrite and delete the backup.
///
/// Both connections are closed (and the close checked) before any file is
/// renamed or deleted: on Windows an open SQLite handle blocks both.
pub(crate) fn migrate_plaintext(db: &Path, key: &HistoryKey) -> rusqlite::Result<()> {
    let tmp = sibling(db, ENCRYPTING_SUFFIX);
    let objects = export_encrypted(db, &tmp, key)?;
    fail_point(1)?;
    // Windows: FlushFileBuffers needs a handle with write access (a read-only
    // handle fails with ERROR_ACCESS_DENIED).
    retry_locked(|| OpenOptions::new().write(true).open(&tmp))
        .and_then(|f| f.sync_all())
        .map_err(io_err)?;
    {
        let check = Connection::open(&tmp)?;
        let verified = verify_copy(&check, key, objects);
        check.close().map_err(|(_, e)| e)?;
        verified?;
    }
    fail_point(2)?;
    // Everything is in the main file (checkpointed above).
    wipe(&sibling(db, "-wal"));
    wipe(&sibling(db, "-shm"));
    let backup = sibling(db, PLAIN_BACKUP_SUFFIX);
    let dir = db.parent().unwrap_or(Path::new("."));
    rename_file(db, &backup).map_err(io_err)?;
    sync_dir(dir);
    fail_point(3)?;
    rename_file(&tmp, db).map_err(io_err)?;
    sync_dir(dir);
    wipe(&backup);
    sync_dir(dir);
    Ok(())
}

/// Checkpoints the plaintext database and exports it to `tmp`, encrypted.
/// Returns the number of schema objects (for `verify_copy`). The connection
/// is closed on return, its WAL kept (but emptied into the main file) so that
/// `wipe` can overwrite it.
fn export_encrypted(db: &Path, tmp: &Path, key: &HistoryKey) -> rusqlite::Result<i64> {
    let plain = Connection::open(db)?;
    let exported = (|| {
        // Keep the WAL file on close so it can be overwritten afterwards
        // instead of just being unlinked (its pages are plaintext).
        persist_wal(&plain);
        let busy: i64 = plain.query_row("PRAGMA wal_checkpoint(FULL)", [], |r| r.get(0))?;
        if busy != 0 {
            return Err(rusqlite::Error::ToSqlConversionFailure(
                "the history database is in use".into(),
            ));
        }
        let objects: i64 =
            plain.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
        let version: i64 = plain.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        plain.execute(
            "ATTACH DATABASE ?1 AS encrypted KEY ?2",
            rusqlite::params![tmp.to_string_lossy(), key.raw_key().as_str()],
        )?;
        let copied = plain
            .query_row("SELECT sqlcipher_export('encrypted')", [], |_| Ok(()))
            .and_then(|()| {
                plain.execute_batch(&format!("PRAGMA encrypted.user_version = {version};"))
            });
        // Detach even after a failed export, so the copy's handle is released.
        let detached = plain.execute_batch("DETACH DATABASE encrypted;");
        copied.and(detached).map(|()| objects)
    })();
    // An unchecked drop could leave the files open (and locked on Windows).
    plain.close().map_err(|(_, e)| e)?;
    exported
}

fn verify_copy(check: &Connection, key: &HistoryKey, objects: i64) -> rusqlite::Result<()> {
    apply_key(check, key)?;
    let ok: String = check.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    let n: i64 = check.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
    if ok != "ok" || n != objects {
        return Err(rusqlite::Error::ToSqlConversionFailure(
            format!("encrypted copy failed verification ({ok}, {n}/{objects})").into(),
        ));
    }
    Ok(())
}

fn io_err(e: std::io::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(e))
}

#[cfg(test)]
thread_local! {
    /// Tests: `migrate_plaintext` fails at this step (0: never).
    static FAIL_AT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

fn fail_point(_step: u8) -> rusqlite::Result<()> {
    #[cfg(test)]
    if FAIL_AT.with(|f| f.get()) == _step {
        return Err(io_err(std::io::Error::other(format!("fail point {_step}"))));
    }
    Ok(())
}

fn persist_wal(conn: &Connection) {
    let mut on: std::os::raw::c_int = 1;
    // SAFETY: valid open handle; SQLITE_FCNTL_PERSIST_WAL takes a pointer to an int.
    unsafe {
        rusqlite::ffi::sqlite3_file_control(
            conn.handle(),
            c"main".as_ptr(),
            rusqlite::ffi::SQLITE_FCNTL_PERSIST_WAL,
            (&mut on as *mut std::os::raw::c_int).cast(),
        );
    }
}

/// Overwrites a file with zeros, flushes it and deletes it. Best effort: on
/// copy-on-write file systems and SSDs old blocks may survive the overwrite.
pub fn wipe(path: &Path) {
    let overwrite = || -> std::io::Result<()> {
        let mut f = retry_locked(|| OpenOptions::new().write(true).open(path))?;
        let mut left = f.metadata()?.len();
        let zeros = [0u8; 64 * 1024];
        while left > 0 {
            let n = left.min(zeros.len() as u64) as usize;
            f.write_all(&zeros[..n])?;
            left -= n as u64;
        }
        f.sync_all()
        // `f` is closed here, before the file is removed.
    };
    match overwrite() {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => eprintln!("pastetense: overwrite {}: {e}", path.display()),
    }
    match remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!("pastetense: remove {}: {e}", path.display()),
    }
}

/// Runs `op` again while it fails with ERROR_ACCESS_DENIED or
/// ERROR_SHARING_VIOLATION (Windows; about 1.3 s in all): antivirus or the
/// search indexer may hold a file for a moment after it was written or
/// closed. Elsewhere `op` runs once.
pub(crate) fn retry_locked<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    #[cfg(windows)]
    {
        const ERROR_ACCESS_DENIED: i32 = 5;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        let mut delay = std::time::Duration::from_millis(10);
        for _ in 0..7 {
            match op() {
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
                    ) =>
                {
                    std::thread::sleep(delay);
                    delay *= 2;
                }
                r => return r,
            }
        }
    }
    op()
}

/// Deletes a file (see `retry_locked`).
pub(crate) fn remove_file(path: &Path) -> std::io::Result<()> {
    retry_locked(|| fs::remove_file(path))
}

/// Renames a file, replacing `to` if it exists (see `retry_locked`). On
/// Windows the rename is written through to disk before this returns
/// (`sync_dir` cannot do that there).
pub(crate) fn rename_file(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
        let (from, to) = (wide(from), wide(to));
        retry_locked(|| {
            // SAFETY: both are NUL-terminated UTF-16 strings that outlive the call.
            unsafe {
                MoveFileExW(
                    PCWSTR(from.as_ptr()),
                    PCWSTR(to.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            }
            .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
        })
    }
    #[cfg(not(windows))]
    retry_locked(|| fs::rename(from, to))
}

/// Makes renames in `dir` durable (no-op where directories cannot be opened).
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::cell::RefCell;

    /// In-memory key store; `broken` makes every call fail like a locked keychain.
    #[derive(Default)]
    pub struct FakeKeys {
        pub value: RefCell<Option<String>>,
        pub broken: bool,
    }

    impl KeyStore for FakeKeys {
        fn load(&self) -> Result<Option<String>, String> {
            if self.broken {
                return Err("keychain locked".into());
            }
            Ok(self.value.borrow().clone())
        }
        fn save(&self, value: &str) -> Result<(), String> {
            if self.broken {
                return Err("keychain locked".into());
            }
            *self.value.borrow_mut() = Some(value.to_string());
            Ok(())
        }
    }

    pub fn test_key() -> HistoryKey {
        HistoryKey::from_hex(&"ab".repeat(32)).unwrap()
    }

    const SECRET: &str = "とても秘密な合言葉 correct-horse-battery-staple";

    /// A database as 0.1.0 wrote it (plaintext, WAL mode), with unflushed WAL pages.
    fn plaintext_db(path: &Path) -> Connection {
        let c = Connection::open(path).unwrap();
        c.pragma_update(None, "journal_mode", "WAL").unwrap();
        // Schema as 0.1.0 shipped it (text only, FTS index).
        c.execute_batch(crate::db::SCHEMA).unwrap();
        c.execute_batch("PRAGMA wal_autocheckpoint = 0;").unwrap();
        c.execute(
            "INSERT INTO items (content, hash, created_at, last_used_at, char_count)
             VALUES (?1, 1, 5, 5, 10)",
            [SECRET],
        )
        .unwrap();
        c.execute(
            "INSERT INTO settings VALUES ('hotkey', 'Alt+Space'), ('max_items', '42')",
            [],
        )
        .unwrap();
        c
    }

    /// `plaintext_db` as a crash of 0.1.0 left it: the row only in the WAL.
    /// (The files are copied while open and put back after a clean close:
    /// leaking the connection instead would keep them locked on Windows.)
    fn crashed_plaintext_db(path: &Path) {
        let wal = sibling(path, "-wal");
        let old = plaintext_db(path);
        let (main, log) = (fs::read(path).unwrap(), fs::read(&wal).unwrap());
        old.close().unwrap();
        fs::write(path, main).unwrap();
        fs::write(&wal, log).unwrap();
        assert!(contains(&wal, "correct-horse"));
    }

    fn contains(path: &Path, needle: &str) -> bool {
        let Ok(bytes) = fs::read(path) else {
            return false;
        };
        bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    fn texts(c: &Connection) -> Vec<String> {
        crate::db::list(c, "", 10)
            .unwrap()
            .into_iter()
            .map(|i| i.preview)
            .collect()
    }

    #[test]
    fn new_history_is_encrypted_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let keys = FakeKeys::default();
        let o = open_history(dir.path(), &keys, 1).unwrap();
        assert!(!o.ephemeral && o.notice.is_none() && !o.migrated);
        crate::db::save(&o.conn, SECRET, 1).unwrap();
        let db = dir.path().join(DB_FILE);
        // While open, the row is in the WAL: encrypted there too.
        let wal = sibling(&db, "-wal");
        assert!(fs::metadata(&wal).unwrap().len() > 0);
        for name in names(dir.path()) {
            assert!(
                !contains(&dir.path().join(&name), "correct-horse"),
                "{name}"
            );
        }
        drop(o);
        assert_eq!(file_state(&db).unwrap(), FileState::Opaque);
        assert!(!contains(&db, "correct-horse"));
        assert_eq!(keys.value.borrow().as_ref().unwrap().len(), 64);
        // A plain SQLite connection cannot read it.
        let plain = Connection::open(&db).unwrap();
        assert!(plain
            .query_row("SELECT count(*) FROM sqlite_master", [], |r| r
                .get::<_, i64>(0))
            .is_err());
        let o = open_history(dir.path(), &keys, 2).unwrap();
        assert_eq!(texts(&o.conn), [SECRET]);
        assert!(o.notice.is_none());
    }

    #[test]
    fn plaintext_history_is_migrated_and_wiped() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join(DB_FILE);
        crashed_plaintext_db(&db);

        let keys = FakeKeys::default();
        let o = open_history(dir.path(), &keys, 1).unwrap();
        assert!(o.migrated && o.notice.is_none());
        assert_eq!(texts(&o.conn), [SECRET]);
        let s = crate::db::load_settings(&o.conn).unwrap();
        assert_eq!((s.hotkey.as_str(), s.max_items), ("Alt+Space", 42));
        assert_eq!(
            crate::db::list(&o.conn, "合言葉", 10).unwrap().len(),
            1,
            "FTS rebuilt"
        );
        drop(o);
        for name in names(dir.path()) {
            assert!(
                !contains(&dir.path().join(&name), "correct-horse"),
                "plaintext left in {name}"
            );
            assert!(
                !name.contains("plaintext") && !name.contains("encrypting"),
                "{name}"
            );
        }
        assert_eq!(file_state(&db).unwrap(), FileState::Opaque);
        // Second start: nothing to migrate.
        let o = open_history(dir.path(), &keys, 2).unwrap();
        assert!(!o.migrated);
        assert_eq!(texts(&o.conn), [SECRET]);
    }

    #[test]
    fn interrupted_migration_recovers_at_every_step() {
        let key = test_key();
        // 1. Crash while exporting: a partial copy next to the plaintext.
        // 2. Crash after renaming the plaintext away (copy not yet swapped in).
        // 3. Crash after the swap, before the backup was wiped.
        for step in 1..=3 {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join(DB_FILE);
            drop(plaintext_db(&db));
            let tmp = sibling(&db, ENCRYPTING_SUFFIX);
            let backup = sibling(&db, PLAIN_BACKUP_SUFFIX);
            match step {
                1 => fs::write(&tmp, b"half an export").unwrap(),
                2 => {
                    fs::rename(&db, &backup).unwrap();
                    fs::write(&tmp, b"complete but unverified").unwrap();
                }
                _ => {
                    // Do the real migration, then put a plaintext backup back.
                    fs::copy(&db, dir.path().join("copy")).unwrap();
                    migrate_plaintext(&db, &key).unwrap();
                    fs::rename(dir.path().join("copy"), &backup).unwrap();
                }
            }
            let keys = FakeKeys::default();
            *keys.value.borrow_mut() = Some(key.to_hex().to_string());
            let o = open_history(dir.path(), &keys, 1).unwrap();
            assert_eq!(texts(&o.conn), [SECRET], "step {step}");
            assert!(o.notice.is_none(), "step {step}");
            drop(o);
            assert!(!tmp.exists() && !backup.exists(), "step {step}");
            for name in names(dir.path()) {
                assert!(
                    !contains(&dir.path().join(&name), "correct-horse"),
                    "step {step}: plaintext left in {name}"
                );
            }
        }
    }

    #[test]
    fn failed_migration_keeps_the_plaintext_history_and_retries() {
        // 1. Export failed. 2. Copy unverified. 3. Plaintext already renamed away.
        for step in 1..=3 {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join(DB_FILE);
            crashed_plaintext_db(&db);
            let keys = FakeKeys::default();
            FAIL_AT.with(|f| f.set(step));
            let o = open_history(dir.path(), &keys, 1);
            FAIL_AT.with(|f| f.set(0));
            let o = o.unwrap();
            assert_eq!(o.notice, Some(NOT_ENCRYPTED_NOTICE), "step {step}");
            assert!(!o.ephemeral && !o.migrated, "step {step}");
            assert_eq!(o.images_dir, dir.path().join(IMAGES_DIR));
            assert_eq!(texts(&o.conn), [SECRET], "step {step}");
            crate::db::save(&o.conn, "added meanwhile", 9).unwrap();
            drop(o);
            assert_eq!(file_state(&db).unwrap(), FileState::Plaintext);
            assert!(keys.value.borrow().is_some(), "key kept for the retry");
            let files = names(dir.path());
            assert!(
                !files
                    .iter()
                    .any(|n| n.contains("encrypting") || n.contains("plaintext")),
                "step {step}: {files:?}"
            );

            // Next start: migrated, nothing lost.
            let o = open_history(dir.path(), &keys, 2).unwrap();
            assert!(o.migrated && o.notice.is_none(), "step {step}");
            assert_eq!(texts(&o.conn), ["added meanwhile", SECRET], "step {step}");
            drop(o);
            for name in names(dir.path()) {
                assert!(
                    !contains(&dir.path().join(&name), "correct-horse"),
                    "step {step}: plaintext left in {name}"
                );
            }
        }
    }

    #[test]
    fn missing_or_wrong_key_moves_the_history_aside() {
        for wrong in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let keys = FakeKeys::default();
            let o = open_history(dir.path(), &keys, 1).unwrap();
            crate::db::save(&o.conn, SECRET, 1).unwrap();
            drop(o);
            fs::create_dir_all(dir.path().join(IMAGES_DIR)).unwrap();
            fs::write(dir.path().join(IMAGES_DIR).join("x"), b"sealed").unwrap();

            // Keychain reset (or a key that does not fit this database).
            *keys.value.borrow_mut() = wrong.then(|| "cd".repeat(32));
            let o = open_history(dir.path(), &keys, 777).unwrap();
            assert_eq!(o.notice, Some(KEY_RESET_NOTICE));
            assert!(!o.ephemeral);
            assert!(texts(&o.conn).is_empty());
            crate::db::save(&o.conn, "fresh", 2).unwrap();
            drop(o);
            let new_key = keys.value.borrow().clone().unwrap();
            assert_ne!(
                Some(new_key.as_str()),
                wrong.then(|| "cd".repeat(32)).as_deref()
            );
            let files = names(dir.path());
            assert!(
                files.contains(&"history.unreadable-777.sqlite3".to_string()),
                "{files:?}"
            );
            assert!(
                files.contains(&"images.unreadable-777".to_string()),
                "{files:?}"
            );

            // The new history is the normal one from now on; no second notice.
            let o = open_history(dir.path(), &keys, 3).unwrap();
            assert_eq!(o.notice, None);
            assert_eq!(texts(&o.conn), ["fresh"]);
        }
    }

    #[test]
    fn unreadable_keychain_keeps_files_and_runs_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let good = FakeKeys::default();
        let o = open_history(dir.path(), &good, 1).unwrap();
        crate::db::save(&o.conn, SECRET, 1).unwrap();
        drop(o);
        let before = names(dir.path());

        let broken = FakeKeys {
            broken: true,
            ..Default::default()
        };
        let o = open_history(dir.path(), &broken, 2).unwrap();
        assert!(o.ephemeral);
        assert_eq!(o.notice, Some(EPHEMERAL_NOTICE));
        assert_eq!(o.images_dir, dir.path().join(SESSION_IMAGES_DIR));
        assert!(texts(&o.conn).is_empty());
        drop(o);
        assert_eq!(names(dir.path()), before, "nothing on disk touched");
        // Once the keychain answers again, the history is back.
        let o = open_history(dir.path(), &good, 3).unwrap();
        assert_eq!(texts(&o.conn), [SECRET]);
    }

    #[test]
    fn derived_keys_differ_by_info() {
        let k = test_key();
        assert_eq!(*k.derive(b"a"), *k.derive(b"a"));
        assert_ne!(*k.derive(b"a"), *k.derive(b"b"));
        assert_ne!(k.derive(b"a").as_ref(), k.0.as_ref());
    }

    #[test]
    fn wipe_overwrites_then_removes() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        fs::write(&p, vec![7u8; 200_000]).unwrap();
        wipe(&p);
        assert!(!p.exists());
        wipe(&p); // missing: no-op
    }
}
