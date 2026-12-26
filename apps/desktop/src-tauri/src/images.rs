//! Image history: decoding what the clipboard holds, limits, content keys,
//! encrypted PNG files + thumbnails in `<app data>/images/`, and cleanup.
//!
//! Images never live in SQLite: a row only carries the key, size and byte count.
//! Files are `<key>.png.enc` (full image) and `<key>.thumb.png.enc` (at most
//! `THUMB_MAX` px on the long side), where `key` is 32 hex chars of
//! SHA-256(width, height, RGBA). Each file is `MAGIC` + 24-byte nonce +
//! XChaCha20-Poly1305 ciphertext of the PNG, with the plaintext file name as
//! associated data (see `ImageCipher`). Images are local unless image sync is
//! turned on (see `sync::store`; pixels then travel as encrypted Drive blobs).

use std::io::Cursor;
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::XChaCha20Poly1305;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ImageEncoder, ImageFormat, ImageReader, Limits, RgbaImage};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::atrest::{wipe, HistoryKey};

/// Larger images are not recorded (hole `too_large`).
pub const MAX_SIDE: u32 = 8192;
pub const MAX_RGBA_BYTES: u64 = 40 * 1024 * 1024;
/// Thumbnails fit in this many px (a 96 px box at 2x).
pub const THUMB_MAX: u32 = 192;
/// Hex characters of a key (128 bits).
const KEY_LEN: usize = 32;
const THUMB_SUFFIX: &str = ".thumb.png";
/// Suffix of sealed files on disk.
const ENC_SUFFIX: &str = ".enc";
/// File header of a sealed image.
const MAGIC: &[u8; 6] = b"PTIMG1";
const NONCE_LEN: usize = 24;
/// HKDF info for the image key (derived from the history key).
const KEY_INFO: &[u8] = b"pastetense-images-v1";

/// What the clipboard held, as read by `platform::read_image`.
pub enum ClipImage {
    /// Encoded PNG (macOS `public.png` / TIFF converted by AppKit, Windows "PNG").
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    Png(Vec<u8>),
    /// Already decoded RGBA8 (arboard on Windows DIB / Linux).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Rgba {
        width: u32,
        height: u32,
        bytes: Vec<u8>,
    },
    /// Known to be over the limits before decoding.
    TooLarge,
}

/// A decoded image ready to store.
pub struct Decoded {
    pub key: String,
    /// `items.hash` (first 8 bytes of the digest), for dedupe like texts.
    pub hash: i64,
    pub rgba: RgbaImage,
    /// The clipboard's own PNG, written as-is instead of re-encoding.
    pub source_png: Option<Vec<u8>>,
}

pub enum Prepared {
    Image(Decoded),
    TooLarge,
    Unreadable,
}

pub fn within_limits(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_SIDE
        && height <= MAX_SIDE
        && u64::from(width) * u64::from(height) * 4 <= MAX_RGBA_BYTES
}

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    // 16-bit PNGs decode to twice the RGBA8 size before conversion.
    limits.max_alloc = Some(MAX_RGBA_BYTES * 2 + 1024 * 1024);
    limits
}

/// Decodes a PNG to RGBA8, refusing (cheaply, from the header) anything over the limits.
pub fn decode_png(png: &[u8]) -> Prepared {
    let header = ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
    match header.into_dimensions() {
        Ok((w, h)) if !within_limits(w, h) => return Prepared::TooLarge,
        Ok(_) => {}
        Err(_) => return Prepared::Unreadable,
    }
    let mut reader = ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
    reader.limits(decode_limits());
    match reader.decode() {
        Ok(img) => Prepared::Image(keyed(img.into_rgba8(), None)),
        Err(_) => Prepared::Unreadable,
    }
}

/// Limits, decode and key. Runs on the image worker, never the watcher thread.
pub fn prepare(clip: ClipImage) -> Prepared {
    match clip {
        ClipImage::TooLarge => Prepared::TooLarge,
        ClipImage::Png(png) => match decode_png(&png) {
            Prepared::Image(mut d) => {
                d.source_png = Some(png);
                Prepared::Image(d)
            }
            other => other,
        },
        ClipImage::Rgba {
            width,
            height,
            bytes,
        } => {
            if !within_limits(width, height) {
                return Prepared::TooLarge;
            }
            match RgbaImage::from_raw(width, height, bytes) {
                Some(img) => Prepared::Image(keyed(img, None)),
                None => Prepared::Unreadable,
            }
        }
    }
}

fn keyed(rgba: RgbaImage, source_png: Option<Vec<u8>>) -> Decoded {
    let (key, hash) = content_key(rgba.width(), rgba.height(), rgba.as_raw());
    Decoded {
        key,
        hash,
        rgba,
        source_png,
    }
}

/// SHA-256 over (width, height, RGBA): the same pixels are the same item,
/// whatever format the clipboard carried them in.
pub fn content_key(width: u32, height: u32, rgba: &[u8]) -> (String, i64) {
    let mut h = Sha256::new();
    h.update(width.to_le_bytes());
    h.update(height.to_le_bytes());
    h.update(rgba);
    let digest = h.finalize();
    let key = hex::encode(&digest[..KEY_LEN / 2]);
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    (key, i64::from_be_bytes(first))
}

/// `items.hash` of an image from its key (the digest's first 8 bytes, as in
/// `content_key`), so a synced image dedupes against a local copy.
pub fn hash_of_key(key: &str) -> Option<i64> {
    if !is_key(key) {
        return None;
    }
    let bytes = hex::decode(&key[..16]).ok()?;
    Some(i64::from_be_bytes(bytes.try_into().ok()?))
}

pub fn is_key(s: &str) -> bool {
    s.len() == KEY_LEN && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn encode_png(img: &RgbaImage, compression: CompressionType) -> image::ImageResult<Vec<u8>> {
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, compression, FilterType::Adaptive).write_image(
        img.as_raw(),
        img.width(),
        img.height(),
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(out)
}

/// Fits `img` into `THUMB_MAX` × `THUMB_MAX` (never upscales).
pub fn thumbnail(img: &RgbaImage) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w <= THUMB_MAX && h <= THUMB_MAX {
        return img.clone();
    }
    let scale = f64::from(THUMB_MAX) / f64::from(w.max(h));
    let tw = ((f64::from(w) * scale).round() as u32).clamp(1, THUMB_MAX);
    let th = ((f64::from(h) * scale).round() as u32).clamp(1, THUMB_MAX);
    // Area averaging: fast and clean for large reductions.
    image::imageops::thumbnail(img, tw, th)
}

/// Encoded files for one image, built off the database lock.
pub struct Encoded {
    pub png: Vec<u8>,
    pub thumb: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Consumes the decoded pixels (they are dropped as soon as encoding is done).
pub fn encode(d: Decoded) -> image::ImageResult<Encoded> {
    let (width, height) = d.rgba.dimensions();
    let thumb = encode_png(&thumbnail(&d.rgba), CompressionType::Default)?;
    let png = match d.source_png {
        Some(png) => png,
        None => encode_png(&d.rgba, CompressionType::Fast)?,
    };
    Ok(Encoded {
        png,
        thumb,
        width,
        height,
    })
}

/// Full image decoded for pasting (macOS hands AppKit the PNG itself).
#[cfg(not(target_os = "macos"))]
pub fn decode_for_paste(png: &[u8]) -> Result<RgbaImage, String> {
    match decode_png(png) {
        Prepared::Image(d) => Ok(d.rgba),
        Prepared::TooLarge => Err("画像が大きすぎます".into()),
        Prepared::Unreadable => Err("画像を読み込めません".into()),
    }
}

/// Windows `CF_DIBV5` bytes: a `BITMAPV5HEADER`, then 32-bit BGRA rows, bottom
/// row first (Word and WordPad cannot paste a top-down bitmap).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn dibv5(img: &RgbaImage) -> Vec<u8> {
    const HEADER_LEN: usize = 124;
    const BI_BITFIELDS: u32 = 3;
    const LCS_SRGB: u32 = 0x7352_4742;
    const LCS_GM_IMAGES: u32 = 4;
    let (width, height) = img.dimensions();
    let pixels = img.as_raw();
    let mut out = vec![0u8; HEADER_LEN + pixels.len()];
    let (header, rows) = out.split_at_mut(HEADER_LEN);
    for (offset, value) in [
        (0, HEADER_LEN as u32),
        (4, width),
        (8, height),
        // bV5Planes = 1, bV5BitCount = 32 (16 bits each)
        (12, 1 | 32 << 16),
        (16, BI_BITFIELDS),
        (20, pixels.len() as u32),
        // Red, green, blue and alpha masks.
        (40, 0x00ff_0000),
        (44, 0x0000_ff00),
        (48, 0x0000_00ff),
        (52, 0xff00_0000),
        (56, LCS_SRGB),
        (108, LCS_GM_IMAGES),
    ] {
        header[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let stride = width as usize * 4;
    for (dst, src) in rows
        .chunks_exact_mut(stride)
        .zip(pixels.chunks_exact(stride).rev())
    {
        dst.copy_from_slice(src);
        for px in dst.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
    }
    out
}

/// Seals image files with a key derived from the history key.
pub struct ImageCipher {
    key: Zeroizing<[u8; 32]>,
}

impl ImageCipher {
    pub fn new(history: &HistoryKey) -> Self {
        Self {
            key: history.derive(KEY_INFO),
        }
    }

    fn aead(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new((&*self.key).into())
    }

    /// `MAGIC` + nonce + ciphertext. `name` (the plaintext file name) is bound
    /// as associated data, so a thumbnail cannot be swapped for another file.
    pub fn seal(&self, name: &str, plain: &[u8]) -> std::io::Result<Vec<u8>> {
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|e| std::io::Error::other(e.to_string()))?;
        let ct = self
            .aead()
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: plain,
                    aad: name.as_bytes(),
                },
            )
            .map_err(|_| std::io::Error::other("image encryption failed"))?;
        let mut out = Vec::with_capacity(MAGIC.len() + NONCE_LEN + ct.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn open(&self, name: &str, sealed: &[u8]) -> std::io::Result<Vec<u8>> {
        let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "unreadable image file");
        let rest = sealed.strip_prefix(MAGIC.as_slice()).ok_or_else(bad)?;
        if rest.len() < NONCE_LEN + 16 {
            return Err(bad());
        }
        let (nonce, ct) = rest.split_at(NONCE_LEN);
        let nonce: &[u8; NONCE_LEN] = nonce.try_into().map_err(|_| bad())?;
        self.aead()
            .decrypt(
                nonce.into(),
                Payload {
                    msg: ct,
                    aad: name.as_bytes(),
                },
            )
            .map_err(|_| bad())
    }
}

fn full_name(key: &str) -> String {
    format!("{key}.png")
}

fn thumb_name(key: &str) -> String {
    format!("{key}{THUMB_SUFFIX}")
}

/// `<app data>/images`.
pub struct ImageStore {
    dir: PathBuf,
    cipher: ImageCipher,
}

impl ImageStore {
    pub fn new(dir: PathBuf, cipher: ImageCipher) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir, cipher })
    }

    pub fn full_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{}{ENC_SUFFIX}", full_name(key)))
    }

    pub fn thumb_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{}{ENC_SUFFIX}", thumb_name(key)))
    }

    /// Seals and writes both files (temp + rename, so a reader never sees half a file).
    pub fn write(&self, key: &str, enc: &Encoded) -> std::io::Result<()> {
        let full = self.cipher.seal(&full_name(key), &enc.png)?;
        let thumb = self.cipher.seal(&thumb_name(key), &enc.thumb)?;
        write_atomic(&self.full_path(key), &full)?;
        write_atomic(&self.thumb_path(key), &thumb)
    }

    /// The full PNG, decrypted in memory (only for pasting).
    pub fn read_png(&self, key: &str) -> std::io::Result<Vec<u8>> {
        if !is_key(key) {
            return Err(std::io::Error::other("invalid image key"));
        }
        let sealed = std::fs::read(self.full_path(key))?;
        self.cipher.open(&full_name(key), &sealed)
    }

    /// The thumbnail PNG for a request path of the image scheme, decrypted in
    /// memory. Only `/<key>.thumb.png` is served; anything else is refused.
    pub fn serve_thumb(&self, request_path: &str) -> Option<Vec<u8>> {
        let key = thumb_key(request_path)?;
        let sealed = std::fs::read(self.thumb_path(key)).ok()?;
        self.cipher.open(&thumb_name(key), &sealed).ok()
    }

    fn remove(&self, key: &str) {
        for path in [self.full_path(key), self.thumb_path(key)] {
            match crate::atrest::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => eprintln!("pastetense: remove {}: {e}", path.display()),
            }
        }
    }

    /// Deletes the files of image rows deleted since the last sweep (any path:
    /// delete, clear, prune, sync). A key copied again in the meantime is kept.
    pub fn sweep(&self, conn: &Connection) -> rusqlite::Result<usize> {
        let keys: Vec<String> = conn
            .prepare(
                "SELECT key FROM image_trash
                 WHERE key NOT IN (SELECT image_key FROM items WHERE image_key IS NOT NULL)",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for key in keys.iter().filter(|k| is_key(k)) {
            self.remove(key);
        }
        conn.execute("DELETE FROM image_trash", [])?;
        Ok(keys.len())
    }

    /// At startup, before `cleanup_orphans`: seals the plaintext files of
    /// earlier versions (`<key>.png`, `<key>.thumb.png`) and wipes the
    /// originals. Safe to interrupt: a file is only wiped once its sealed
    /// copy is in place, and a half-done pair is simply sealed again.
    pub fn migrate_plaintext(&self) -> std::io::Result<usize> {
        let mut n = 0;
        for entry in std::fs::read_dir(&self.dir)?.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let (key, sealed_path) = if let Some(k) = name.strip_suffix(THUMB_SUFFIX) {
                (k, self.thumb_path(k))
            } else if let Some(k) = name.strip_suffix(".png") {
                (k, self.full_path(k))
            } else {
                continue;
            };
            if !is_key(key) || !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let plain = std::fs::read(entry.path())?;
            write_atomic(&sealed_path, &self.cipher.seal(name, &plain)?)?;
            wipe(&entry.path());
            n += 1;
        }
        Ok(n)
    }

    /// At startup: removes files no row refers to (crash between writing files
    /// and inserting the row, leftovers of an interrupted sweep, temp files).
    /// Anything that is not a sealed file may hold plaintext and is overwritten first.
    pub fn cleanup_orphans(&self, conn: &Connection) -> rusqlite::Result<usize> {
        self.sweep(conn)?;
        let Ok(dir) = std::fs::read_dir(&self.dir) else {
            return Ok(0);
        };
        let mut known = std::collections::HashSet::new();
        let mut stmt = conn.prepare("SELECT image_key FROM items WHERE image_key IS NOT NULL")?;
        for key in stmt.query_map([], |r| r.get::<_, String>(0))? {
            known.insert(key?);
        }
        let mut n = 0;
        for entry in dir.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let keep = file_key(name).is_some_and(|k| known.contains(k));
            if keep || !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            if name.ends_with(ENC_SUFFIX) {
                if crate::atrest::remove_file(&entry.path()).is_err() {
                    continue;
                }
            } else {
                wipe(&entry.path());
            }
            n += 1;
        }
        Ok(n)
    }
}

/// Request path of the thumbnail scheme → image key. Only `/<key>.thumb.png`
/// (one path segment, lowercase hex key) is accepted.
pub fn thumb_key(request_path: &str) -> Option<&str> {
    let name = request_path.strip_prefix('/').unwrap_or(request_path);
    let key = name.strip_suffix(THUMB_SUFFIX)?;
    is_key(key).then_some(key)
}

/// `<key>.png.enc` / `<key>.thumb.png.enc` → key.
fn file_key(name: &str) -> Option<&str> {
    let name = name.strip_suffix(ENC_SUFFIX)?;
    let key = name
        .strip_suffix(THUMB_SUFFIX)
        .or_else(|| name.strip_suffix(".png"))?;
    is_key(key).then_some(key)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    // std's rename replaces a target another reader has open (POSIX semantics
    // on Windows), which `atrest::rename_file` (MoveFileExW) would refuse.
    crate::atrest::retry_locked(|| std::fs::rename(&tmp, path))
}

/// URL of a thumbnail for the webview (custom scheme, see `lib.rs`).
pub fn thumb_url(key: &str) -> String {
    if cfg!(windows) {
        format!("http://{SCHEME}.localhost/{key}{THUMB_SUFFIX}")
    } else {
        format!("{SCHEME}://localhost/{key}{THUMB_SUFFIX}")
    }
}

pub const SCHEME: &str = "pastetense-img";

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A small RGBA test image whose pixels depend on `seed`.
    pub fn sample(width: u32, height: u32, seed: u8) -> RgbaImage {
        RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([
                (x as u8).wrapping_add(seed),
                (y as u8).wrapping_mul(3),
                seed,
                if (x + y) % 7 == 0 { 0 } else { 255 },
            ])
        })
    }

    pub fn png_of(img: &RgbaImage) -> Vec<u8> {
        encode_png(img, CompressionType::Fast).unwrap()
    }

    #[test]
    fn limits() {
        assert!(within_limits(1, 1));
        assert!(within_limits(8192, 1));
        assert!(!within_limits(8193, 1));
        assert!(!within_limits(0, 10));
        // 4000 × 3000 × 4 = 48 MB > 40 MB
        assert!(!within_limits(4000, 3000));
        assert!(within_limits(3840, 2160));
    }

    #[test]
    fn too_large_png_is_refused_from_the_header() {
        // A 9000 × 1 PNG is tiny on disk but over the side limit.
        let wide = png_of(&RgbaImage::new(9000, 1));
        assert!(matches!(prepare(ClipImage::Png(wide)), Prepared::TooLarge));
        assert!(matches!(
            prepare(ClipImage::Rgba {
                width: 9000,
                height: 1,
                bytes: vec![0; 9000 * 4]
            }),
            Prepared::TooLarge
        ));
        assert!(matches!(
            prepare(ClipImage::Png(b"not a png".to_vec())),
            Prepared::Unreadable
        ));
    }

    #[test]
    fn same_pixels_same_key_whatever_the_format() {
        let img = sample(40, 30, 1);
        let Prepared::Image(a) = prepare(ClipImage::Png(png_of(&img))) else {
            panic!()
        };
        let Prepared::Image(b) = prepare(ClipImage::Rgba {
            width: 40,
            height: 30,
            bytes: img.as_raw().clone(),
        }) else {
            panic!()
        };
        assert_eq!(a.key, b.key);
        assert_eq!(a.hash, b.hash);
        assert!(is_key(&a.key));
        let (other, _) = content_key(30, 40, img.as_raw());
        assert_ne!(other, a.key, "dimensions are part of the key");
    }

    #[test]
    fn thumbnail_fits_and_keeps_aspect() {
        assert_eq!(thumbnail(&sample(1280, 720, 0)).dimensions(), (192, 108));
        assert_eq!(thumbnail(&sample(300, 1200, 0)).dimensions(), (48, 192));
        assert_eq!(thumbnail(&sample(4000, 2, 0)).dimensions(), (192, 1));
        assert_eq!(
            thumbnail(&sample(50, 20, 0)).dimensions(),
            (50, 20),
            "no upscaling"
        );
        let Prepared::Image(d) = prepare(ClipImage::Png(png_of(&sample(640, 480, 2)))) else {
            panic!()
        };
        let enc = encode(d).unwrap();
        assert_eq!((enc.width, enc.height), (640, 480));
        let Prepared::Image(t) = decode_png(&enc.thumb) else {
            panic!()
        };
        assert_eq!(t.rgba.dimensions(), (192, 144));
    }

    pub fn store_in(dir: &Path) -> ImageStore {
        ImageStore::new(
            dir.join("images"),
            ImageCipher::new(&crate::atrest::tests::test_key()),
        )
        .unwrap()
    }

    #[test]
    fn thumb_paths_are_validated() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let key = "0123456789abcdef0123456789abcdef";
        assert_eq!(thumb_key(&format!("/{key}.thumb.png")), Some(key));
        for bad in [
            "/../history.sqlite3",
            "/..%2Fhistory.sqlite3",
            &format!("/{key}.png"),
            &format!("/../{key}.thumb.png"),
            &format!("/sub/{key}.thumb.png"),
            "/0123456789ABCDEF0123456789ABCDEF.thumb.png",
            "/0123456789abcdef.thumb.png",
            "/.thumb.png",
            "",
            "/",
            &format!("/{key}.thumb.png/.."),
            &format!("/{key}.thumb.png?x=1"),
            &format!("/{}.thumb.png", "z".repeat(32)),
        ] {
            assert_eq!(thumb_key(bad), None, "{bad}");
            assert_eq!(store.serve_thumb(bad), None, "{bad}");
        }
        assert!(store.read_png("../x").is_err());
    }

    fn stored(store: &ImageStore, img: &RgbaImage) -> (String, Encoded) {
        let Prepared::Image(d) = prepare(ClipImage::Png(png_of(img))) else {
            panic!()
        };
        let key = d.key.clone();
        let enc = encode(d).unwrap();
        store.write(&key, &enc).unwrap();
        (key, enc)
    }

    #[test]
    fn files_are_sealed_and_served_decrypted() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let (key, enc) = stored(&store, &sample(300, 200, 3));
        let raw = std::fs::read(store.full_path(&key)).unwrap();
        assert!(raw.starts_with(b"PTIMG1"));
        assert!(image::load_from_memory(&raw).is_err(), "not a PNG on disk");
        assert!(!raw.windows(4).any(|w| w == b"IHDR"));
        let raw_thumb = std::fs::read(store.thumb_path(&key)).unwrap();
        assert!(image::load_from_memory(&raw_thumb).is_err());

        // Paste path: the full PNG; scheme handler: the thumbnail PNG.
        assert_eq!(store.read_png(&key).unwrap(), enc.png);
        let served = store.serve_thumb(&format!("/{key}.thumb.png")).unwrap();
        assert_eq!(served, enc.thumb);
        assert_eq!(image::load_from_memory(&served).unwrap().width(), 192);

        // Wrong key, tampering, or a swapped file are all refused.
        let other = ImageStore::new(
            dir.path().join("images"),
            ImageCipher::new(&crate::atrest::HistoryKey::generate().unwrap()),
        )
        .unwrap();
        assert!(other.read_png(&key).is_err());
        assert_eq!(other.serve_thumb(&format!("/{key}.thumb.png")), None);
        let mut tampered = raw.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        std::fs::write(store.full_path(&key), &tampered).unwrap();
        assert!(store.read_png(&key).is_err());
        std::fs::write(store.full_path(&key), &raw_thumb).unwrap();
        assert!(
            store.read_png(&key).is_err(),
            "thumbnail cannot pose as the full image"
        );
    }

    #[test]
    fn plaintext_files_are_migrated_and_orphans_wiped() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let img = sample(400, 100, 4);
        let Prepared::Image(d) = prepare(ClipImage::Png(png_of(&img))) else {
            panic!()
        };
        let key = d.key.clone();
        let enc = encode(d).unwrap();
        // As 0.1.0 wrote them, plus an orphan and a stray temp file.
        let root = dir.path().join("images");
        std::fs::write(root.join(format!("{key}.png")), &enc.png).unwrap();
        std::fs::write(root.join(format!("{key}.thumb.png")), &enc.thumb).unwrap();
        let orphan = "ffffffffffffffffffffffffffffffff";
        std::fs::write(root.join(format!("{orphan}.png")), &enc.png).unwrap();
        std::fs::write(root.join(format!("{key}.tmp")), &enc.png).unwrap();

        assert_eq!(store.migrate_plaintext().unwrap(), 3);
        assert_eq!(store.migrate_plaintext().unwrap(), 0, "idempotent");
        assert_eq!(store.read_png(&key).unwrap(), enc.png);
        assert_eq!(
            store.serve_thumb(&format!("/{key}.thumb.png")).unwrap(),
            enc.thumb
        );

        let c = crate::db::open_in_memory().unwrap();
        crate::db::save_image(
            &c,
            &crate::db::NewImage {
                key: &key,
                hash: 1,
                width: 400,
                height: 100,
                bytes: enc.png.len() as i64,
            },
            1,
        )
        .unwrap();
        assert_eq!(store.cleanup_orphans(&c).unwrap(), 2);
        let mut names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [format!("{key}.png.enc"), format!("{key}.thumb.png.enc")]
        );
    }

    #[test]
    fn dibv5_is_bottom_up_bgra() {
        let img = RgbaImage::from_raw(
            2,
            2,
            vec![
                1, 2, 3, 4, 5, 6, 7, 8, // top row
                9, 10, 11, 12, 13, 14, 15, 16, // bottom row
            ],
        )
        .unwrap();
        let dib = dibv5(&img);
        let field = |at: usize| u32::from_le_bytes(dib[at..at + 4].try_into().unwrap());
        assert_eq!(field(0), 124, "header size");
        assert_eq!((field(4), field(8)), (2, 2), "positive height: bottom-up");
        assert_eq!(dib[12..16], [1, 0, 32, 0], "one plane, 32 bits");
        assert_eq!((field(16), field(20)), (3, 16), "bit fields, pixel bytes");
        assert_eq!(
            [field(40), field(44), field(48), field(52)],
            [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0xff00_0000]
        );
        assert_eq!(&dib[56..60], b"BGRs", "sRGB");
        assert_eq!(
            dib[124..],
            [11, 10, 9, 12, 15, 14, 13, 16, 3, 2, 1, 4, 7, 6, 5, 8]
        );
    }

    #[test]
    fn hash_of_key_matches_content_key() {
        let img = sample(33, 21, 5);
        let (key, hash) = content_key(img.width(), img.height(), img.as_raw());
        assert_eq!(hash_of_key(&key), Some(hash));
        assert_eq!(hash_of_key("nope"), None);
    }
}
